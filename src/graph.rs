//! Read pw-dump's initial array and subsequent deltas from one subscription.
use crate::recorder::{Kind, Op, Record, State};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Graph {
    objects: BTreeMap<u64, Object>,
    generations: BTreeMap<u64, u64>,
    next: u64,
    default: Option<String>,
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
                continue;
            }
            let kind = match item["type"].as_str() {
                Some("PipeWire:Interface:Node") => Kind::Node,
                Some("PipeWire:Interface:Port") => Kind::Port,
                Some("PipeWire:Interface:Link") => Kind::Link,
                Some("PipeWire:Interface:Metadata") => {
                    if let Some(values) = item["metadata"].as_array() {
                        for v in values {
                            if v["key"] == "default.audio.source" {
                                self.default = v["value"]["name"].as_str().map(str::to_owned);
                            }
                        }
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
        json!({"connected":true,"nodes":nodes.into_iter().map(|(_,v)|v).collect::<Vec<_>>(),
            "default_input":self.default,"links":links,"statistics":null,"statistics_reason":"unsupported",
            "creation_permission":null,"remnants":null})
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
        if let Some(name) = &self.default {
            let mut r = Record::new(0, Kind::Default, Op::Add, 0);
            r.to = self
                .objects
                .values()
                .find(|o| &o.name == name)
                .map(|o| o.row.object_id);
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
        for (id, &r) in &current {
            let op = match self.visible.get(id) {
                Some(old) if *old == r => continue,
                Some(_) => Op::Change,
                None if initial => Op::Snapshot,
                None => Op::Add,
            };
            events.push(Record { t_ns: now, op, ..r });
        }
        self.visible = current;
        events
    }
}
