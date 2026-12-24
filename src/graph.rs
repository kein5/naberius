//! Read pw-dump's initial array and subsequent deltas from one subscription.
use crate::recorder::{Kind, Op, Record, State};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Graph {
    objects: BTreeMap<u64, Object>,
    generations: BTreeMap<u64, u64>,
    next: u64,
    default_metadata: BTreeMap<u64, Option<u64>>,
    default_input: Option<(u64, String)>,
    visible_default_name: Option<String>,
    visible: BTreeMap<u64, Record>,
}
struct Object {
    row: Record,
    serial: u64,
    name: String,
    app: String,
    input: Option<u64>,
    output: Option<u64>,
}
impl Graph {
    fn forget_default_metadata(&mut self, id: u64) {
        self.default_metadata.remove(&id);
        self.clear_default_input(id);
    }

    fn clear_default_input(&mut self, id: u64) {
        if self
            .default_input
            .as_ref()
            .is_some_and(|(owner, _)| *owner == id)
        {
            self.default_input = None;
        }
    }

    /// Returns whether this batch supplied registry state for startup.
    /// Tracked objects need a serial, but other interfaces such as Core do not.
    pub fn update(&mut self, items: impl IntoIterator<Item = Value>) -> bool {
        let mut has_registry_state = false;
        for mut item in items {
            let Some(id) = item["id"].as_u64() else {
                continue;
            };
            if item.get("info") == Some(&Value::Null) {
                self.objects.remove(&id);
                self.forget_default_metadata(id);
                continue;
            }
            let Some(interface) = item["type"]
                .as_str()
                .and_then(|s| s.strip_prefix("PipeWire:Interface:"))
            else {
                continue;
            };
            let kind = match interface {
                "" => continue,
                "Node" => Kind::Node,
                "Port" => Kind::Port,
                "Link" => Kind::Link,
                "Metadata" => {
                    has_registry_state = true;
                    // Registry IDs can change interfaces without an intervening removal.
                    self.objects.remove(&id);
                    let serial = item["props"]["object.serial"].as_u64();
                    // A replacement can reuse the ID without a removal notification.
                    if let (Some(Some(old)), Some(new)) = (self.default_metadata.get(&id), serial)
                        && *old != new
                    {
                        self.forget_default_metadata(id);
                    }
                    // Property deltas can omit the name, even after a key was removed.
                    match item["props"].get("metadata.name") {
                        None if self.default_metadata.contains_key(&id) => (),
                        Some(name) if name == "default" => (),
                        Some(_) => {
                            self.forget_default_metadata(id);
                            continue;
                        }
                        None => continue,
                    }
                    let known = self.default_metadata.entry(id).or_default();
                    *known = serial.or(*known);
                    // Monitor batches contain deltas. An empty array doesn't identify the deleted key.
                    if let Some(values) = item["metadata"].as_array()
                        && let Some(source) = values
                            .iter()
                            .rfind(|v| v["subject"] == 0 && v["key"] == "default.audio.source")
                    {
                        if let Some(name) = source["value"]["name"]
                            .as_str()
                            .filter(|name| !name.trim().is_empty())
                        {
                            self.default_input = Some((id, name.to_owned()));
                        } else {
                            // A previous owner can still send a late key removal.
                            self.clear_default_input(id);
                        }
                    }
                    continue;
                }
                _ => {
                    has_registry_state = true;
                    // The new interface is not tracked, but it owns this ID now.
                    self.objects.remove(&id);
                    self.forget_default_metadata(id);
                    continue;
                }
            };
            let info = &item["info"];
            let p = &info["props"];
            self.forget_default_metadata(id);
            let state = match info["state"].as_str() {
                Some("running" | "active") => Some(State::Active),
                Some("paused" | "idle") => Some(State::Idle),
                Some("error") => Some(State::Error),
                Some("suspended") => Some(State::Suspended),
                _ => None,
            };
            let Some(serial) = p["object.serial"].as_u64() else {
                // A new interface invalidates the old owner even before we can track its replacement.
                if let Some(old) = self.objects.get_mut(&id) {
                    if old.row.kind != kind {
                        self.objects.remove(&id);
                    } else if matches!(kind, Kind::Node | Kind::Link)
                        && info.get("props").is_none()
                        && info["state"].is_string()
                        && let Some([field]) = info["change-mask"].as_array().map(Vec::as_slice)
                        && field == "state"
                    {
                        // A state-only delta cannot establish identity or replace endpoints.
                        old.row.state = state;
                    }
                }
                continue;
            };
            has_registry_state = true;
            let mut row = if let Some(old) = self
                .objects
                .get(&id)
                .filter(|o| o.serial == serial && o.row.kind == kind)
            {
                old.row
            } else {
                self.next += 1;
                let generation = self.generations.entry(id).or_default();
                *generation += 1;
                Record {
                    generation: *generation,
                    ..Record::new(0, kind, Op::Add, self.next)
                }
            };
            row.state = state;
            // A port's owner is not a fallback for a missing link endpoint.
            let (input, output) = match kind {
                Kind::Link => (
                    info["input-node-id"].as_u64(),
                    info["output-node-id"].as_u64(),
                ),
                Kind::Port => (p["node.id"].as_u64(), None),
                _ => (None, None),
            };
            // Only nodes participate in name lookup. Reuse the decoded strings.
            let (name, app) = if kind == Kind::Node {
                let props = &mut item["info"]["props"];
                let mut take_name = |key: &str| match props.get_mut(key) {
                    Some(Value::String(value)) => std::mem::take(value),
                    _ => String::new(),
                };
                (take_name("node.name"), take_name("application.name"))
            } else {
                (String::new(), String::new())
            };
            self.objects.insert(
                id,
                Object {
                    row,
                    serial,
                    name,
                    app,
                    input,
                    output,
                },
            );
        }
        has_registry_state
    }
    fn targets(&self, target: Option<&str>) -> impl Iterator<Item = (u64, &Object)> {
        let valid_name = target.is_none_or(crate::is_target_name);
        let serial = target
            .and_then(|t| t.strip_prefix("serial:"))
            .map(str::parse::<u64>);
        self.objects
            .iter()
            .filter(move |(_, o)| {
                o.row.kind == Kind::Node
                    && match &serial {
                        Some(number) => number.as_ref() == Ok(&o.serial),
                        None => valid_name && target.is_none_or(|t| t == o.app || t == o.name),
                    }
            })
            .map(|(&id, o)| (id, o))
    }
    pub fn unique_target(&self, target: &str) -> Option<u64> {
        let mut matches = self.targets(Some(target));
        let (id, _) = matches.next()?;
        matches.next().is_none().then_some(id)
    }
    fn default_input_serial(&self, counts: &BTreeMap<u64, usize>) -> Option<u64> {
        let (_, name) = self.default_input.as_ref()?;
        // Metadata refers to node.name, even outside the requested target.
        let mut matches = self.targets(None).filter(|(_, node)| node.name == *name);
        let (_, node) = matches.next()?;
        (matches.next().is_none() && counts[&node.serial] == 1).then_some(node.serial)
    }
    pub fn doctor(&self, target: Option<&str>) -> Value {
        // Serial selectors must be unique even outside the requested target.
        let mut counts = BTreeMap::new();
        for (_, node) in self.targets(None) {
            *counts.entry(node.serial).or_insert(0usize) += 1;
        }
        let nodes: Vec<_> = self.targets(target).collect();
        let links: Vec<_> = self
            .objects
            .values()
            .filter(|o| {
                o.row.kind == Kind::Link
                    // targets() preserves the registry ID order of the BTreeMap.
                    && target.is_none_or(|_| {
                        o.input.is_some_and(|input| {
                            nodes.binary_search_by_key(&input, |(id, _)| *id).is_ok()
                        })
                    })
            })
            .map(|o| {
                let serial = |id: Option<u64>| {
                    let node = self.node(id?)?;
                    (counts[&node.serial] == 1).then_some(node.serial)
                };
                json!({"from":serial(o.output),"to":serial(o.input),"state":o.row.state})
            })
            .collect();
        let hint = match (target, nodes.as_slice()) {
            (_, []) if counts.is_empty() => Some(
                "No nodes are visible. Run naberius doctor in the same PipeWire session as the app while it is using audio.".to_owned(),
            ),
            (Some(_), []) => {
                Some("No matching node. Run naberius doctor to list available nodes.".to_owned())
            }
            (Some(_), [(_, node)]) => {
                let mut advice = Vec::new();
                if counts[&node.serial] > 1 {
                    advice.push("Another node shares this serial. Use the same --target name with naberius diagnose.");
                }
                if links.is_empty() {
                    advice.push("No incoming links are visible for this node. Check the app's input selection and run naberius doctor again while the app is using that input.");
                }
                (!advice.is_empty()).then(|| advice.join(" "))
            }
            (Some(_), [_, _, ..]) => {
                Some(
                    match nodes.iter().find(|(_, node)| counts[&node.serial] == 1) {
                        Some((_, node)) => format!(
                            "Multiple matching nodes. Choose one by serial, for example --target serial:{}.",
                            node.serial
                        ),
                        None => {
                            // Name selectors match both fields, but each node counts only once.
                            let mut names = BTreeMap::new();
                            for (_, node) in self.targets(None) {
                                *names.entry(node.name.as_str()).or_insert(0usize) += 1;
                                if node.app != node.name {
                                    *names.entry(node.app.as_str()).or_insert(0) += 1;
                                }
                            }
                            let unique =
                                |name: &str| crate::is_target_name(name) && names[name] == 1;
                            let advice = if nodes.iter().any(|(_, node)| unique(&node.name)) {
                                "Run naberius doctor and choose a unique node name."
                            } else if nodes.iter().any(|(_, node)| unique(&node.app)) {
                                "Run naberius doctor and choose a unique application name."
                            } else {
                                "Run naberius doctor again when the target can be distinguished by name or serial."
                            };
                            format!("Multiple matching nodes share serial numbers. {advice}")
                        }
                    },
                )
            }
            _ => None,
        };
        let nodes = nodes
            .into_iter()
            .map(|(_, o)| json!({"serial":o.serial,"app":o.app,"node":o.name,"state":o.row.state}))
            .collect();
        let mut result = json!({"connected":true,
            "default_input":self.default_input.as_ref().map(|(_, name)| name),
            "default_input_serial":self.default_input_serial(&counts),"statistics":null,"statistics_reason":"unsupported",
            "creation_permission":null,"remnants":null});
        result["nodes"] = Value::Array(nodes);
        result["links"] = Value::Array(links);
        if let Some(hint) = hint {
            result["hint"] = json!(hint);
        }
        result
    }
    fn node(&self, id: u64) -> Option<&Object> {
        self.objects.get(&id).filter(|o| o.row.kind == Kind::Node)
    }
    pub fn identity(&self, id: u64) -> Option<u64> {
        self.node(id).map(|o| o.row.object_id)
    }
    fn upstream_nodes(&self, target: u64) -> BTreeSet<u64> {
        // Index incoming edges once, even when link IDs run against traversal order.
        let mut incoming = BTreeMap::<u64, Vec<u64>>::new();
        for o in self.objects.values() {
            if let (Some(from), Some(to)) = (o.output, o.input) {
                incoming.entry(to).or_default().push(from);
            }
        }
        let mut pending = vec![target];
        let mut nodes = BTreeSet::from([target]);
        while let Some(to) = pending.pop() {
            if let Some(sources) = incoming.get(&to) {
                for &from in sources {
                    if self.node(from).is_some() && nodes.insert(from) {
                        pending.push(from);
                    }
                }
            }
        }
        nodes
    }

    pub fn changes(
        &mut self,
        target: impl Into<Option<u64>>,
        now: i64,
        initial: bool,
    ) -> Vec<Record> {
        // Target loss still needs path removals and global default updates.
        let nodes = target
            .into()
            .map(|id| self.upstream_nodes(id))
            .unwrap_or_default();
        let local = |id: Option<u64>| self.identity(id?);
        let default_name = self.default_input.as_ref().map(|(_, name)| name.as_str());
        let mut default_id = None;
        let mut ambiguous = false;
        let mut current = BTreeMap::new();
        for (&id, o) in &self.objects {
            let mut r = o.row;
            if r.kind == Kind::Node {
                // Resolve across all nodes before filtering to the target's upstream path.
                if !ambiguous && !o.name.is_empty() && default_name == Some(o.name.as_str()) {
                    ambiguous = default_id.replace(r.object_id).is_some();
                }
                if !nodes.contains(&id) {
                    continue;
                }
            } else {
                if !o.input.is_some_and(|id| nodes.contains(&id)) {
                    continue;
                }
                // PipeWire announces a destroyed node before the links attached to it.
                r.from = local(o.output).or_else(|| self.visible.get(&r.object_id)?.from);
                r.to = local(o.input);
            }
            current.insert(r.object_id, r);
        }
        // Different defaults can both resolve to None. Keep names out of Record.
        let default_changed = self.visible_default_name.as_deref() != default_name;
        if default_changed {
            self.visible_default_name = default_name.map(str::to_owned);
        }
        if default_name.is_some() {
            let mut r = Record::new(0, Kind::Default, Op::Add, 0);
            if !ambiguous {
                r.to = default_id;
            }
            current.insert(0, r);
        }
        let mut events = vec![];
        for (id, row) in &self.visible {
            if !current.contains_key(id) {
                let mut r = *row;
                if r.kind == Kind::Default {
                    r.from = r.to.take();
                }
                events.push(Record {
                    t_ns: now,
                    op: Op::Remove,
                    ..r
                });
            }
        }
        for (id, &row) in &current {
            let mut r = row;
            let op = match self.visible.get(id) {
                Some(old) if *old == r && !(r.kind == Kind::Default && default_changed) => continue,
                Some(old) => {
                    if r.kind == Kind::Default {
                        r.from = old.to;
                    }
                    Op::Change
                }
                None if initial => Op::Snapshot,
                None => Op::Add,
            };
            events.push(Record { t_ns: now, op, ..r });
        }
        self.visible = current;
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u64) -> Value {
        json!({"id":id,"type":"PipeWire:Interface:Node",
        "info":{"props":{"object.serial":id+100}}})
    }

    fn link(id: u64, from: u64, to: u64) -> Value {
        json!({"id":id,"type":"PipeWire:Interface:Link",
        "info":{"output-node-id":from,"input-node-id":to,"props":{"object.serial":id+100}}})
    }

    #[test]
    fn only_nodes_retain_names_for_target_selection() {
        let mut graph = Graph::default();
        let port = json!({"id":3,"type":"PipeWire:Interface:Port",
            "info":{"props":{"object.serial":103,"node.id":1}}});
        let mut items = [node(1), link(2, 1, 1), port];
        for item in &mut items {
            item["info"]["props"]["node.name"] = json!("mic");
            item["info"]["props"]["application.name"] = json!("app");
        }
        graph.update(items);
        assert_eq!(graph.unique_target("mic"), Some(1));
        assert_eq!(graph.unique_target("app"), Some(1));
        for id in [2, 3] {
            let object = &graph.objects[&id];
            assert!(object.name.is_empty() && object.app.is_empty());
            assert_eq!(object.input, Some(1));
        }
    }

    #[test]
    fn upstream_walk_handles_cycles_and_excludes_downstream_nodes() {
        let mut graph = Graph::default();
        graph.update(vec![
            node(1),
            node(2),
            node(3),
            node(4),
            node(5),
            link(6, 1, 2),
            link(7, 2, 1),
            link(8, 2, 3),
            link(9, 4, 3),
            link(10, 3, 5),
        ]);
        let rows = graph.changes(3, 0, true);
        assert_eq!(
            rows.iter().map(|r| r.object_id).collect::<Vec<_>>(),
            [1, 2, 3, 4, 6, 7, 8, 9]
        );
        assert!(graph.changes(3, 1, false).is_empty());
        graph.update(vec![json!({"id":8,"info":null})]);
        let removed = graph.changes(3, 2, false);
        assert!(removed.iter().all(|r| r.op == Op::Remove));
        assert_eq!(
            removed.iter().map(|r| r.object_id).collect::<Vec<_>>(),
            [1, 2, 6, 7, 8]
        );
    }

    #[test]
    fn target_loss_retires_the_path_but_still_reports_default_updates() {
        let mut graph = Graph::default();
        let mut mic = node(1);
        mic["info"]["props"]["node.name"] = json!("mic");
        graph.update(vec![mic, node(2), link(3, 1, 2)]);
        let path = graph.changes(2, 0, true);
        assert_eq!(path.len(), 3);

        graph.update(vec![
            json!({"id":2,"info":null}),
            json!({"id":4,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]}),
        ]);
        let changes = graph.changes(None, 1, false);
        assert_eq!(changes.len(), 4);
        for (removed, original) in changes.iter().zip(path) {
            assert_eq!(
                *removed,
                Record {
                    t_ns: 1,
                    op: Op::Remove,
                    ..original
                }
            );
        }
        let default = changes[3];
        assert_eq!(
            (default.kind, default.op, default.to),
            (Kind::Default, Op::Add, graph.identity(1))
        );
        assert!(graph.changes(None, 2, false).is_empty());
    }

    #[test]
    fn only_link_endpoints_can_extend_the_upstream_path() {
        let mut graph = Graph::default();
        let mut incomplete = link(3, 1, 2);
        incomplete["info"]["input-node-id"] = Value::Null;
        incomplete["info"]["props"]["node.id"] = json!(2);
        let port = json!({"id":4,"type":"PipeWire:Interface:Port",
            "info":{"output-node-id":1,"props":{"object.serial":104,"node.id":2}}});
        graph.update(vec![node(1), node(2), incomplete, port]);

        assert_eq!(graph.doctor(Some("serial:102"))["links"], json!([]));
        let rows = graph.changes(2, 0, true);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, Kind::Node);
        assert_eq!(rows[1].kind, Kind::Port);
        assert_eq!((rows[1].from, rows[1].to), (None, Some(rows[0].object_id)));
    }

    #[test]
    fn an_interface_change_replaces_the_object_even_when_the_serial_matches() {
        let mut graph = Graph::default();
        graph.update(vec![node(1), node(2), link(3, 1, 2)]);
        graph.changes(2, 0, true);
        let original = graph.identity(1).unwrap();

        graph.update(vec![json!({"id":1,"type":"PipeWire:Interface:Port",
            "info":{"props":{"object.serial":101,"node.id":2}}})]);
        assert_eq!(graph.identity(1), None);
        let changes = graph.changes(2, 1, false);
        assert!(
            changes
                .iter()
                .any(|r| r.object_id == original && r.op == Op::Remove)
        );
        let port = changes.iter().find(|r| r.kind == Kind::Port).unwrap();
        assert_eq!(port.op, Op::Add);
        assert_ne!(port.object_id, original);
        assert_eq!(port.generation, 2);
        assert_eq!(port.to, graph.identity(2));
    }

    #[test]
    fn metadata_and_nodes_cannot_share_a_reused_registry_id() {
        let mut graph = Graph::default();
        graph.update(vec![node(1)]);
        let original = graph.identity(1).unwrap();
        graph.changes(1, 0, true);

        graph.update(vec![json!({
            "id":1, "type":"PipeWire:Interface:Metadata",
            "props":{"metadata.name":"default"},
            "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]
        })]);
        assert_eq!(graph.identity(1), None);
        assert_eq!(graph.doctor(None)["default_input"], "mic");
        let changes = graph.changes(1, 1, false);
        assert!(
            changes
                .iter()
                .any(|r| r.object_id == original && r.op == Op::Remove)
        );

        graph.update(vec![node(1)]);
        assert!(graph.doctor(None)["default_input"].is_null());
        let changes = graph.changes(1, 2, false);
        assert!(
            changes
                .iter()
                .any(|r| r.kind == Kind::Default && r.op == Op::Remove)
        );
        let restored = changes.iter().find(|r| r.kind == Kind::Node).unwrap();
        assert_ne!(restored.object_id, original);
        assert_eq!(restored.generation, 2);
    }

    #[test]
    fn state_only_deltas_keep_known_node_and_link_identities() {
        let mut graph = Graph::default();
        let delta = |id, kind: &str, state: &str| {
            json!({
                "id":id, "type":format!("PipeWire:Interface:{kind}"),
                "info":{"change-mask":["state"], "state":state}
            })
        };
        let update = delta(1, "Node", "error");
        assert!(!graph.update(vec![update.clone()]));
        assert_eq!(graph.identity(1), None);

        graph.update(vec![node(1), node(2), link(3, 1, 2)]);
        let source = graph.identity(1);
        let target = graph.identity(2);
        graph.changes(2, 0, true);
        assert!(!graph.update(vec![update.clone(), delta(3, "Link", "active")]));
        let changes = graph.changes(2, 1, false);
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|r| r.op == Op::Change));
        assert_eq!(Some(changes[0].object_id), source);
        assert_eq!(changes[0].state, Some(State::Error));
        assert_eq!(changes[1].state, Some(State::Active));
        assert_eq!((changes[1].from, changes[1].to), (source, target));

        let mut malformed = delta(1, "Node", "idle");
        malformed["info"]["props"] = json!({"object.serial":"bad"});
        let mut mixed = delta(3, "Link", "error");
        mixed["info"]["change-mask"] = json!(["state", "props"]);
        graph.update(vec![malformed, delta(3, "Link", "active"), mixed]);
        assert!(graph.changes(2, 2, false).is_empty());
        graph.update(vec![json!({"id":1,"info":null}), update]);
        assert_eq!(graph.identity(1), None);
    }

    #[test]
    fn a_serialless_interface_change_retires_only_incompatible_state() {
        let mut graph = Graph::default();
        graph.update(vec![
            node(1),
            json!({"id":2,"type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]}),
        ]);
        let original = graph.identity(1).unwrap();
        graph.changes(1, 0, true);

        assert!(!graph.update(vec![json!({"id":1,"type":"PipeWire:Interface:Node"})]));
        assert_eq!(graph.identity(1), Some(original));
        assert!(graph.changes(1, 1, false).is_empty());

        assert!(!graph.update(vec![
            json!({"id":1,"type":"PipeWire:Interface:Port"}),
            json!({"id":2,"type":"PipeWire:Interface:Link","info":{"props":{"object.serial":"bad"}}}),
        ]));
        assert_eq!(graph.identity(1), None);
        assert!(graph.doctor(None)["default_input"].is_null());
        let changes = graph.changes(1, 2, false);
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|r| r.op == Op::Remove));

        graph.update(vec![node(1)]);
        assert_ne!(graph.identity(1).unwrap(), original);
        assert_eq!(graph.changes(1, 3, false)[0].generation, 2);
    }

    #[test]
    fn untracked_interfaces_retire_the_previous_registry_owner() {
        let mut graph = Graph::default();
        graph.update(vec![
            node(1),
            json!({
                "id":2, "type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]
            }),
        ]);
        let original = graph.identity(1).unwrap();
        graph.changes(1, 0, true);

        graph.update(vec![
            json!({"id":1}),
            json!({"id":1,"type":"PipeWire:Interface:"}),
            json!({"id":2,"type":"unknown"}),
        ]);
        assert!(graph.changes(1, 1, false).is_empty());

        graph.update(vec![
            json!({"id":1,"type":"PipeWire:Interface:Client","info":{"props":{"object.serial":201}}}),
            json!({"id":2,"type":"PipeWire:Interface:Device","info":{"props":{"object.serial":202}}}),
        ]);
        assert_eq!(graph.identity(1), None);
        assert!(graph.doctor(None)["default_input"].is_null());
        let changes = graph.changes(1, 2, false);
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|r| r.op == Op::Remove));

        graph.update(vec![node(1)]);
        let restored = graph.changes(1, 3, false);
        assert_ne!(restored[0].object_id, original);
        assert_eq!(restored[0].generation, 2);
    }

    #[test]
    fn a_reused_port_id_cannot_stand_in_for_an_upstream_node() {
        let mut graph = Graph::default();
        graph.update(vec![
            node(1),
            node(2),
            node(3),
            link(4, 1, 2),
            link(5, 2, 3),
        ]);
        let initial = graph.changes(3, 0, true);
        assert_eq!(initial.len(), 5);
        assert_eq!(graph.doctor(Some("serial:103"))["links"][0]["from"], 102);
        let source = graph.identity(2);

        graph.update(vec![
            json!({"id":2,"info":null}),
            json!({"id":2,"type":"PipeWire:Interface:Port",
                "info":{"props":{"object.serial":202,"node.id":3}}}),
        ]);
        assert_eq!(
            graph.doctor(Some("serial:103"))["links"],
            json!([{"from":null,"to":103,"state":null}])
        );
        let changes = graph.changes(3, 1, false);
        assert!(changes.iter().any(|r| r.kind == Kind::Node
            && r.op == Op::Remove
            && Some(r.object_id) == graph.identity(1)));
        assert!(
            changes
                .iter()
                .any(|r| r.kind == Kind::Port && r.op == Op::Add)
        );

        graph.update(vec![json!({"id":5,"info":null})]);
        let changes = graph.changes(3, 2, false);
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].kind, changes[0].op), (Kind::Link, Op::Remove));
        assert_eq!(
            (changes[0].from, changes[0].to),
            (source, graph.identity(3))
        );
    }

    #[test]
    fn reused_metadata_id_does_not_inherit_the_previous_default_input() {
        let mut graph = Graph::default();
        let metadata = |props: Value, values: Value| json!({"id":31,"type":"PipeWire:Interface:Metadata","props":props,"metadata":values});
        let source = json!([{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]);
        let mut mic = node(8);
        mic["info"]["props"]["node.name"] = json!("mic");
        graph.update(vec![
            mic,
            metadata(
                json!({"metadata.name":"default","object.serial":41}),
                source.clone(),
            ),
        ]);
        graph.changes(8, 0, true);

        // Partial updates must retain both the current input and the last known serial.
        graph.update(vec![metadata(
            json!({"metadata.name":"default"}),
            json!([]),
        )]);
        assert!(graph.changes(8, 1, false).is_empty());
        graph.update(vec![metadata(
            json!({"metadata.name":"default","object.serial":42}),
            json!([]),
        )]);
        assert!(graph.doctor(None)["default_input"].is_null());
        let removed = graph.changes(8, 2, false);
        assert_eq!(removed.len(), 1);
        assert_eq!(
            (removed[0].kind, removed[0].op, removed[0].from),
            (Kind::Default, Op::Remove, graph.identity(8))
        );

        graph.update(vec![metadata(json!({}), source.clone())]);
        assert_eq!(graph.doctor(None)["default_input"], "mic");
        graph.update(vec![metadata(json!({"object.serial":43}), source)]);
        assert!(graph.doctor(None)["default_input"].is_null());
    }

    #[test]
    fn changing_the_metadata_name_retires_only_the_current_default_owner() {
        let mut graph = Graph::default();
        let metadata = |id, name: &str| {
            json!({
                "id":id, "type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":name},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]
            })
        };
        let mut mic = node(8);
        mic["info"]["props"]["node.name"] = json!("mic");
        graph.update(vec![mic, metadata(31, "default")]);
        graph.changes(8, 0, true);

        graph.update(vec![
            metadata(32, "settings"),
            json!({"id":31,"type":"PipeWire:Interface:Metadata","metadata":[]}),
        ]);
        assert_eq!(graph.doctor(None)["default_input"], "mic");
        assert!(graph.changes(8, 1, false).is_empty());

        graph.update(vec![metadata(31, "settings")]);
        assert!(graph.doctor(None)["default_input"].is_null());
        let changes = graph.changes(8, 2, false);
        assert_eq!(changes.len(), 1);
        let removed = changes[0];
        assert_eq!((removed.kind, removed.op), (Kind::Default, Op::Remove));
        assert_eq!((removed.from, removed.to), (graph.identity(8), None));
        assert!(graph.changes(8, 3, false).is_empty());
    }

    #[test]
    fn default_input_follows_the_global_property_and_its_owner() {
        let mut graph = Graph::default();
        let metadata = |id, name: &str, values: Value| {
            json!({
                "id":id, "type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":name}, "metadata":values
            })
        };
        let source = |subject, name: &str| {
            json!({
                "subject":subject, "key":"default.audio.source", "value":{"name":name}
            })
        };
        let initial = metadata(31, "default", json!([source(0, "mic"), source(8, "other")]));
        graph.update(vec![
            initial.clone(),
            metadata(32, "settings", json!([source(0, "other")])),
        ]);
        assert_eq!(graph.doctor(None)["default_input"], "mic");
        assert_eq!(graph.changes(8, 0, true)[0].op, Op::Snapshot);
        graph.update(vec![json!({"id":32,"info":null})]);
        assert!(graph.changes(8, 1, false).is_empty());

        graph.update(vec![metadata(
            31,
            "default",
            json!([{"subject":0,"key":"default.audio.sink"}]),
        )]);
        assert!(graph.changes(8, 2, false).is_empty());
        graph.update(vec![metadata(31, "default", json!([]))]);
        assert!(graph.changes(8, 3, false).is_empty());
        graph.update(vec![json!({"id":31,"info":null})]);
        assert_eq!(graph.changes(8, 4, false)[0].op, Op::Remove);
        assert!(graph.doctor(None)["default_input"].is_null());
        graph.update(vec![initial]);
        assert_eq!(graph.changes(8, 5, false)[0].op, Op::Add);

        graph.update(vec![metadata(
            31,
            "default",
            json!([source(0, "mic"), source(0, "second"), source(8, "other")]),
        )]);
        assert_eq!(graph.doctor(None)["default_input"], "second");
        assert_eq!(graph.changes(8, 6, false)[0].op, Op::Change);

        graph.update(vec![metadata(
            31,
            "default",
            json!([source(0, "second"), {"subject":0,"key":"default.audio.source","value":null}]),
        )]);
        assert!(graph.doctor(None)["default_input"].is_null());
        assert_eq!(graph.changes(8, 7, false)[0].op, Op::Remove);
    }

    #[test]
    fn unnamed_source_deltas_require_a_known_default_metadata_object() {
        let mut graph = Graph::default();
        let delta = |id, value: Value| {
            json!({
                "id":id,"type":"PipeWire:Interface:Metadata",
                "metadata":[{"subject":0,"key":"default.audio.source","value":value}]
            })
        };
        let mut initial = delta(31, json!({"name":"first"}));
        initial["props"] = json!({"metadata.name":"default"});
        graph.update(vec![initial.clone()]);
        graph.changes(8, 0, true);

        graph.update(vec![
            delta(31, json!({"name":"second"})),
            delta(32, json!({"name":"other"})),
        ]);
        assert_eq!(graph.doctor(None)["default_input"], "second");
        assert_eq!(graph.changes(8, 1, false)[0].op, Op::Change);
        graph.update(vec![delta(31, Value::Null)]);
        assert_eq!(graph.changes(8, 2, false)[0].op, Op::Remove);
        graph.update(vec![delta(31, json!({"name":"third"}))]);
        assert_eq!(graph.changes(8, 3, false)[0].op, Op::Add);

        for replacement in [
            json!({"id":31,"info":null}),
            json!({"id":31,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"settings"}}),
            json!({"id":31,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":""}}),
            json!({"id":31,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":null}}),
            json!({"id":31,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":42}}),
            json!({"id":31,"type":"PipeWire:Interface:Client"}),
            node(31),
        ] {
            graph.update(vec![
                initial.clone(),
                replacement,
                delta(31, json!({"name":"stale"})),
            ]);
            assert!(graph.doctor(None)["default_input"].is_null());
        }
    }

    #[test]
    fn only_the_current_metadata_owner_can_clear_the_default_input() {
        let update = |id, value: Value| {
            json!({
                "id":id,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":value}]
            })
        };
        for cleared in [json!({"name":""}), Value::Null] {
            let mut graph = Graph::default();
            graph.update(vec![update(31, json!({"name":"first"}))]);
            graph.changes(8, 0, true);
            graph.update(vec![update(32, json!({"name":"second"}))]);
            assert_eq!(graph.changes(8, 1, false)[0].op, Op::Change);

            graph.update(vec![update(31, cleared.clone())]);
            assert_eq!(graph.doctor(None)["default_input"], "second");
            assert!(graph.changes(8, 2, false).is_empty());

            graph.update(vec![update(32, cleared)]);
            assert!(graph.doctor(None)["default_input"].is_null());
            assert_eq!(graph.changes(8, 3, false)[0].op, Op::Remove);
        }
    }

    #[test]
    fn blank_default_names_clear_the_input_without_trimming_real_names() {
        let mut graph = Graph::default();
        let source = |name: &str| {
            json!({"id":31,"type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":name}}]})
        };
        graph.update(vec![source(" mic ")]);
        assert_eq!(graph.doctor(None)["default_input"], " mic ");
        assert_eq!(graph.changes(8, 0, true)[0].op, Op::Snapshot);

        graph.update(vec![source(" \t")]);
        assert!(graph.doctor(None)["default_input"].is_null());
        assert_eq!(graph.changes(8, 1, false)[0].op, Op::Remove);
        graph.update(vec![source("　")]);
        assert!(graph.changes(8, 2, false).is_empty());
        graph.update(vec![source("mic")]);
        assert_eq!(graph.changes(8, 3, false)[0].op, Op::Add);
    }

    #[test]
    fn unresolved_default_changes_are_recorded_without_names() {
        let mut graph = Graph::default();
        let default = |name: &str| {
            json!({"id":31,"type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":name}}]})
        };
        graph.update(vec![default("private-first")]);
        assert_eq!(graph.changes(8, 0, true)[0].op, Op::Snapshot);
        graph.update(vec![default("private-second")]);
        let changes = graph.changes(8, 1, false);
        assert_eq!(changes.len(), 1);
        let change = changes[0];
        assert_eq!((change.kind, change.op), (Kind::Default, Op::Change));
        assert_eq!((change.from, change.to), (None, None));
        assert!(!json!(change).to_string().contains("private-"));

        graph.update(vec![default("private-second")]);
        assert!(graph.changes(8, 2, false).is_empty());
        graph.update(vec![json!({"id":31,"info":null})]);
        assert_eq!(graph.changes(8, 3, false)[0].op, Op::Remove);
        graph.update(vec![default("private-second")]);
        assert_eq!(graph.changes(8, 4, false)[0].op, Op::Add);
    }

    #[test]
    fn doctor_resolves_the_default_across_all_nodes_even_when_filtered() {
        let mut graph = Graph::default();
        let node = |id, serial, name| {
            json!({"id":id,"type":"PipeWire:Interface:Node",
            "info":{"props":{"object.serial":serial,"node.name":name,"application.name":"mic"}}})
        };
        let serial = |graph: &Graph| graph.doctor(Some("app"))["default_input_serial"].clone();
        graph.update(vec![
            node(1, 10, "app"),
            json!({"id":31,"type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]}),
        ]);
        assert_eq!(serial(&graph), Value::Null);
        graph.update(vec![node(2, 20, "mic")]);
        assert_eq!(serial(&graph), 20);
        graph.update(vec![node(3, 30, "mic")]);
        assert_eq!(serial(&graph), Value::Null);
        graph.update(vec![node(3, 20, "other")]);
        assert_eq!(serial(&graph), Value::Null);
        graph.update(vec![json!({"id":3,"info":null})]);
        assert_eq!(serial(&graph), 20);
        graph.update(vec![json!({"id":31,"info":null})]);
        assert_eq!(serial(&graph), Value::Null);
    }

    #[test]
    fn recreated_default_source_updates_the_reference_and_the_incoming_link() {
        let mut graph = Graph::default();
        let mic = |serial: u64| {
            json!({"id":10,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":serial,"node.name":"mic"}}})
        };
        graph.update(vec![
            mic(110),
            node(20),
            link(30, 10, 20),
            json!({"id":31,"type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]}),
        ]);
        graph.changes(20, 0, true);
        let target = graph.identity(20).unwrap();
        let old = graph.identity(10).unwrap();

        // The default name stays the same, with no new metadata notification.
        graph.update(vec![
            mic(210),
            json!({"id":30,"info":null}),
            link(40, 10, 20),
        ]);
        let new = graph.identity(10).unwrap();
        assert_ne!(old, new);
        assert_eq!(graph.identity(20), Some(target));
        let changes = graph.changes(20, 1, false);
        assert_eq!(changes.len(), 5);
        let event = |kind, op| {
            changes
                .iter()
                .find(|r| r.kind == kind && r.op == op)
                .unwrap()
        };
        assert_eq!(event(Kind::Node, Op::Remove).object_id, old);
        let added = event(Kind::Node, Op::Add);
        assert_eq!((added.object_id, added.generation), (new, 2));
        let default = event(Kind::Default, Op::Change);
        assert_eq!((default.from, default.to), (Some(old), Some(new)));
        for (op, source) in [(Op::Remove, old), (Op::Add, new)] {
            let edge = event(Kind::Link, op);
            assert_eq!((edge.from, edge.to), (Some(source), Some(target)));
        }
        assert!(graph.changes(20, 2, false).is_empty());
    }

    #[test]
    fn a_link_outliving_its_source_node_still_names_the_source_when_removed() {
        let mut graph = Graph::default();
        graph.update(vec![node(1), node(2), link(3, 1, 2)]);
        graph.changes(2, 0, true);
        let source = graph.identity(1);
        let target = graph.identity(2);

        graph.update(vec![json!({"id":1,"info":null})]);
        let changes = graph.changes(2, 1, false);
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].kind, changes[0].op), (Kind::Node, Op::Remove));

        graph.update(vec![json!({"id":3,"info":null})]);
        let changes = graph.changes(2, 2, false);
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].kind, changes[0].op), (Kind::Link, Op::Remove));
        assert_eq!((changes[0].from, changes[0].to), (source, target));
    }

    #[test]
    fn default_reference_requires_a_unique_node_name() {
        let mut graph = Graph::default();
        graph.update(vec![
            json!({"id":1,"type":"PipeWire:Interface:Port",
                "info":{"props":{"object.serial":10,"node.name":"mic"}}}),
            json!({"id":2,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":20,"node.name":"mic"}}}),
            json!({"id":3,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":30,"node.name":"mic"}}}),
            json!({"id":4,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":40,"node.name":"mic"}}}),
            json!({"id":31,"type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]}),
        ]);
        let initial = graph.changes(2, 0, true);
        let input = initial.iter().find(|r| r.kind == Kind::Default).unwrap();
        assert_eq!(input.to, None);

        graph.update(vec![json!({"id":4,"info":null})]);
        assert!(graph.changes(2, 1, false).is_empty());
        graph.update(vec![json!({"id":3,"info":null})]);
        let changes = graph.changes(2, 2, false);
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].from, changes[0].to), (None, graph.identity(2)));

        graph.update(vec![json!({"id":31,"info":null})]);
        let removed = graph.changes(2, 3, false);
        assert_eq!(removed.len(), 1);
        let row = removed[0];
        assert_eq!((row.kind, row.op), (Kind::Default, Op::Remove));
        assert_eq!((row.from, row.to), (graph.identity(2), None));
        assert!(graph.changes(2, 4, false).is_empty());
    }

    #[test]
    fn default_change_keeps_the_previous_input_only_on_the_transition() {
        let node = |id: u64, name: &str| {
            json!({
                "id":id,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":id,"node.name":name}}
            })
        };
        let default = |name: &str| {
            json!({
                "id":31,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":name}}]
            })
        };
        let mut graph = Graph::default();
        graph.update(vec![node(8, "mic"), node(9, "second"), default("mic")]);
        let mut recorder = crate::recorder::Recorder::new(0, 10, 0);
        for row in graph.changes(8, 0, true) {
            recorder.push(row);
        }
        graph.update(vec![default("second")]);
        let changes = graph.changes(8, 1, false);
        assert_eq!(changes.len(), 1);
        let change = changes[0];
        assert_eq!((change.kind, change.op), (Kind::Default, Op::Change));
        assert_eq!(
            (change.from, change.to),
            (graph.identity(8), graph.identity(9))
        );
        recorder.push(change);
        assert!(graph.changes(8, 2, false).is_empty());

        recorder.mark(12).unwrap();
        let window = recorder.take(13, false).pop().unwrap();
        let snapshot = window
            .events
            .iter()
            .find(|r| r.kind == Kind::Default)
            .unwrap();
        assert_eq!(snapshot.op, Op::Snapshot);
        assert_eq!((snapshot.from, snapshot.to), (None, graph.identity(9)));
    }

    #[test]
    fn serial_hints_must_select_one_node_across_the_whole_graph() {
        let mut graph = Graph::default();
        let node = |id, serial, app| {
            json!({"id":id,"type":"PipeWire:Interface:Node",
            "info":{"props":{"object.serial":serial,"application.name":app}}})
        };
        graph.update(vec![
            node(1, 41, "app"),
            node(2, 42, "app"),
            node(3, 41, "other"),
        ]);
        let report = graph.doctor(Some("app"));
        assert!(
            report["hint"]
                .as_str()
                .unwrap()
                .contains("--target serial:42")
        );
        let duplicate = graph.doctor(Some("serial:41"));
        assert_eq!(duplicate["nodes"].as_array().unwrap().len(), 2);
        let hint = duplicate["hint"].as_str().unwrap();
        assert!(!hint.contains("--target serial:"));
        assert!(hint.contains("naberius doctor"));
    }

    #[test]
    fn name_hints_require_a_selector_that_resolves_to_one_candidate() {
        let node = |id, serial, app, name| {
            json!({"id":id,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":serial,"application.name":app,"node.name":name}}})
        };
        for (name, selectable) in [
            ("", false),
            ("　 ", false),
            (" padded name ", true),
            ("shared", false),
            ("other", false),
            ("serial:99", false),
            ("mic\0hidden", false),
            ("unique", true),
        ] {
            let mut graph = Graph::default();
            graph.update(vec![
                node(1, 41, "shared", name),
                node(2, 41, "shared", ""),
                node(3, 99, "other", "other"),
            ]);
            let report = graph.doctor(Some("shared"));
            let hint = report["hint"].as_str().unwrap();
            assert_eq!(
                hint.contains("choose a unique node name"),
                selectable,
                "{name}: {hint}"
            );
            assert!(hint.contains("naberius doctor"));
            assert_eq!(graph.unique_target(name) == Some(1), selectable);
        }
    }

    #[test]
    fn duplicate_serial_can_still_have_a_unique_application_name() {
        let mut graph = Graph::default();
        graph.update([1, 2].into_iter().map(|id| {
            json!({
                "id":id,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":41,"application.name":format!("app{id}")}}
            })
        }));
        let report = graph.doctor(Some("serial:41"));
        assert!(
            report["hint"]
                .as_str()
                .unwrap()
                .contains("unique application name")
        );
        assert_eq!(graph.unique_target("app1"), Some(1));
    }

    #[test]
    fn doctor_only_reports_globally_unique_link_serials() {
        let mut graph = Graph::default();
        let mut target = node(2);
        target["info"]["props"]["application.name"] = json!("app");
        graph.update(vec![node(1), target, link(3, 1, 2)]);
        let mut duplicate = node(4);
        for (serial, from, to) in [
            (101, Value::Null, json!(102)),
            (102, json!(101), Value::Null),
            (104, json!(101), json!(102)),
        ] {
            duplicate["info"]["props"]["object.serial"] = json!(serial);
            graph.update(vec![duplicate.clone()]);
            for filter in [None, Some("app")] {
                assert_eq!(
                    graph.doctor(filter)["links"],
                    json!([{"from":from,"to":to,"state":null}])
                );
            }
        }
    }

    #[test]
    fn doctor_shows_normalized_node_and_link_states_only() {
        let mut graph = Graph::default();
        let mut target = node(2);
        let mut input = link(3, 1, 2);
        for (raw_node, raw_link, expected_node, expected_link) in [
            ("running", "paused", json!("active"), json!("idle")),
            ("suspended", "active", json!("suspended"), json!("active")),
            ("idle", "error", json!("idle"), json!("error")),
            ("PRIVATE-node", "PRIVATE-link", Value::Null, Value::Null),
        ] {
            target["info"]["state"] = json!(raw_node);
            input["info"]["state"] = json!(raw_link);
            graph.update(vec![node(1), target.clone(), input.clone()]);
            let selected = graph.doctor(Some("serial:102"));
            assert_eq!(selected["nodes"][0].get("state"), Some(&expected_node));
            assert_eq!(selected["links"][0].get("state"), Some(&expected_link));
            let all = graph.doctor(None);
            assert_eq!(all["nodes"][1], selected["nodes"][0]);
            assert_eq!(all["links"], selected["links"]);
            assert!(!all.to_string().contains("PRIVATE"));
        }
    }

    #[test]
    fn doctor_warns_when_a_unique_name_selects_a_shared_serial() {
        let mut graph = Graph::default();
        let mut target = node(2);
        target["info"]["props"]["application.name"] = json!("PRIVATE");
        let mut other = node(4);
        other["info"]["props"]["object.serial"] = json!(102);
        graph.update([node(1), target, other]);
        assert_eq!(graph.unique_target("PRIVATE"), Some(2));
        assert_eq!(graph.unique_target("serial:102"), None);
        for linked in [false, true] {
            if linked {
                graph.update([link(3, 1, 2)]);
            }
            let report = graph.doctor(Some("PRIVATE"));
            let hint = report["hint"].as_str().unwrap();
            assert!(
                hint.contains("same --target") && hint.contains("serial"),
                "{hint}"
            );
            assert!(!hint.contains("PRIVATE"));
            assert_eq!(hint.contains("No incoming links"), !linked);
        }
        graph.update([json!({"id":4,"info":null})]);
        assert!(graph.doctor(Some("PRIVATE")).get("hint").is_none());
    }

    #[test]
    fn doctor_only_suggests_checking_input_for_one_target_without_incoming_links() {
        let mut graph = Graph::default();
        graph.update([node(1), node(2), link(3, 1, 2)]);
        let selected = graph.doctor(Some("serial:101"));
        assert_eq!(selected["links"], json!([]));
        let hint = selected["hint"].as_str().unwrap();
        assert!(
            hint.contains("No incoming links") && hint.contains("naberius doctor"),
            "{hint}"
        );
        assert!(graph.doctor(None).get("hint").is_none());
        assert!(graph.doctor(Some("serial:102")).get("hint").is_none());

        // An unresolved source still counts as an incoming link.
        graph.update([link(4, 99, 1)]);
        let selected = graph.doctor(Some("serial:101"));
        assert_eq!(selected["links"][0].get("from"), Some(&Value::Null));
        assert!(selected.get("hint").is_none());
    }

    #[test]
    fn doctor_filters_links_by_input_across_multiple_matches() {
        let mut graph = Graph::default();
        let node = |id, app| {
            json!({"id":id,"type":"PipeWire:Interface:Node",
            "info":{"props":{"object.serial":100-id,"application.name":app}}})
        };
        let link = |id, from, to| {
            json!({"id":id,"type":"PipeWire:Interface:Link",
            "info":{"output-node-id":from,"input-node-id":to,"props":{"object.serial":id}}})
        };
        graph.update(vec![
            node(9, "app"),
            node(3, "other"),
            node(1, "app"),
            link(10, 3, 9),
            link(11, 3, 1),
            link(12, 9, 3),
            link(13, 3, 8),
        ]);
        assert_eq!(graph.unique_target("app"), None);
        assert_eq!(graph.unique_target("missing"), None);
        assert_eq!(graph.unique_target("other"), Some(3));
        assert_eq!(graph.unique_target("serial:91"), Some(9));
        assert_eq!(
            graph.doctor(Some("app"))["links"],
            json!([
                {"from":97,"to":91,"state":null}, {"from":97,"to":99,"state":null}
            ])
        );
        assert_eq!(graph.doctor(Some("missing"))["links"], json!([]));
        assert_eq!(graph.doctor(None)["links"].as_array().unwrap().len(), 4);
    }
}
