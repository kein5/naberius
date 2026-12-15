//! Read pw-dump's initial array and subsequent deltas from one subscription.
use crate::recorder::{Kind, Op, Record, State};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Graph {
    objects: BTreeMap<u64, Object>,
    generations: BTreeMap<u64, u64>,
    next: u64,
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
    pub fn update(&mut self, items: Vec<Value>) {
        for item in items {
            let Some(id) = item["id"].as_u64() else {
                continue;
            };
            if item.get("info") == Some(&Value::Null) {
                self.objects.remove(&id);
                if self
                    .default_input
                    .as_ref()
                    .is_some_and(|(owner, _)| *owner == id)
                {
                    self.default_input = None;
                }
                continue;
            }
            let kind = match item["type"].as_str() {
                Some("PipeWire:Interface:Node") => Kind::Node,
                Some("PipeWire:Interface:Port") => Kind::Port,
                Some("PipeWire:Interface:Link") => Kind::Link,
                Some("PipeWire:Interface:Metadata") => {
                    // Monitor batches contain deltas. An empty array doesn't identify the deleted key.
                    if item["props"]["metadata.name"] == "default"
                        && let Some(values) = item["metadata"].as_array()
                        && let Some(source) = values
                            .iter()
                            .find(|v| v["subject"] == 0 && v["key"] == "default.audio.source")
                    {
                        self.default_input = source["value"]["name"]
                            .as_str()
                            .map(|name| (id, name.to_owned()));
                    }
                    continue;
                }
                _ => continue,
            };
            let info = &item["info"];
            let p = &info["props"];
            let Some(serial) = p["object.serial"].as_u64() else {
                continue;
            };
            let mut row = if let Some(old) = self.objects.get(&id).filter(|o| o.serial == serial) {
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
            row.state = match info["state"].as_str() {
                Some("running" | "active") => Some(State::Active),
                Some("paused" | "idle") => Some(State::Idle),
                Some("error") => Some(State::Error),
                Some("suspended") => Some(State::Suspended),
                _ => None,
            };
            self.objects.insert(
                id,
                Object {
                    row,
                    serial,
                    name: p["node.name"].as_str().unwrap_or_default().into(),
                    app: p["application.name"].as_str().unwrap_or_default().into(),
                    input: info["input-node-id"]
                        .as_u64()
                        .or_else(|| p["node.id"].as_u64()),
                    output: info["output-node-id"].as_u64(),
                },
            );
        }
    }
    pub fn targets(&self, target: Option<&str>) -> Vec<(u64, Value)> {
        self.objects
            .iter()
            .filter(|(_, o)| {
                o.row.kind == Kind::Node
                    && target.is_none_or(|t| {
                        if let Some(serial) = t.strip_prefix("serial:") {
                            return serial.parse() == Ok(o.serial);
                        }
                        !t.is_empty() && (t == o.app || t == o.name)
                    })
            })
            .map(|(&id, o)| (id, json!({"serial":o.serial,"app":o.app,"node":o.name})))
            .collect()
    }
    pub fn doctor(&self, target: Option<&str>) -> Value {
        let nodes = self.targets(target);
        let links: Vec<_> = self
            .objects
            .values()
            .filter(|o| {
                o.row.kind == Kind::Link
                    && target.is_none_or(|_| nodes.iter().any(|(id, _)| Some(*id) == o.input))
            })
            .map(|o| {
                let serial = |id: Option<u64>| self.objects.get(&id?).map(|o| o.serial);
                json!({"from":serial(o.output),"to":serial(o.input)})
            })
            .collect();
        let hint = match (target, nodes.as_slice()) {
            (Some(_), []) => {
                Some("No matching node. Run naberius doctor to list available nodes.".to_owned())
            }
            (Some(_), [(_, first), _, ..]) => Some(format!(
                "Multiple matching nodes. Choose one by serial, for example --target serial:{}.",
                first["serial"]
            )),
            _ => None,
        };
        let mut result = json!({"connected":true,"nodes":nodes.into_iter().map(|(_,v)|v).collect::<Vec<_>>(),
            "default_input":self.default_input.as_ref().map(|(_, name)| name),"links":links,"statistics":null,"statistics_reason":"unsupported",
            "creation_permission":null,"remnants":null});
        if let Some(hint) = hint {
            result["hint"] = json!(hint);
        }
        result
    }
    pub fn identity(&self, id: u64) -> Option<u64> {
        self.objects.get(&id).map(|o| o.row.object_id)
    }
    pub fn changes(&mut self, target: u64, now: i64, initial: bool) -> Vec<Record> {
        let mut nodes = BTreeSet::from([target]);
        loop {
            let count = nodes.len();
            for o in self.objects.values() {
                if let (Some(from), Some(to)) = (o.output, o.input)
                    && nodes.contains(&to)
                {
                    nodes.insert(from);
                }
            }
            if nodes.len() == count {
                break;
            }
        }
        let local = |id: Option<u64>| self.objects.get(&id?).map(|o| o.row.object_id);
        let mut current = BTreeMap::new();
        for (&id, o) in &self.objects {
            let mut r = o.row;
            if r.kind == Kind::Node {
                if !nodes.contains(&id) {
                    continue;
                }
            } else {
                if !o.input.is_some_and(|id| nodes.contains(&id)) {
                    continue;
                }
                r.from = local(o.output);
                r.to = local(o.input);
            }
            current.insert(r.object_id, r);
        }
        // Different defaults can both resolve to None. Keep names out of Record.
        let default_name = self.default_input.as_ref().map(|(_, name)| name.as_str());
        let default_changed = self.visible_default_name.as_deref() != default_name;
        if default_changed {
            self.visible_default_name = default_name.map(str::to_owned);
        }
        if let Some(name) = default_name {
            let mut r = Record::new(0, Kind::Default, Op::Add, 0);
            let mut candidates = self
                .objects
                .values()
                .filter(|o| o.row.kind == Kind::Node && !name.is_empty() && o.name == name);
            if let (Some(node), None) = (candidates.next(), candidates.next()) {
                r.to = Some(node.row.object_id);
            }
            current.insert(0, r);
        }
        let mut events = vec![];
        for (id, &r) in &self.visible {
            if !current.contains_key(id) {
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
    fn default_reference_requires_a_unique_node_name() {
        let mut graph = Graph::default();
        graph.update(vec![
            json!({"id":1,"type":"PipeWire:Interface:Port",
                "info":{"props":{"object.serial":10,"node.name":"mic"}}}),
            json!({"id":2,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":20,"node.name":"mic"}}}),
            json!({"id":3,"type":"PipeWire:Interface:Node",
                "info":{"props":{"object.serial":30,"node.name":"mic"}}}),
            json!({"id":31,"type":"PipeWire:Interface:Metadata",
                "props":{"metadata.name":"default"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"mic"}}]}),
        ]);
        let initial = graph.changes(2, 0, true);
        let input = initial.iter().find(|r| r.kind == Kind::Default).unwrap();
        assert_eq!(input.to, None);

        graph.update(vec![json!({"id":3,"info":null})]);
        let changes = graph.changes(2, 1, false);
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].from, changes[0].to), (None, graph.identity(2)));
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
}
