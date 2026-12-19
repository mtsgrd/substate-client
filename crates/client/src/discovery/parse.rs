//! Read a single workflow as data. Keep parser errors private because they
//! can quote repository contents, including credentials.
use serde::de::{DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::fmt;

pub(super) fn json(text: &str) -> Option<Value> {
    if text.len() as u64 > super::MAX_BYTES {
        return None;
    }
    let mut de = serde_json::Deserializer::from_str(text);
    let root = Node(24).deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some(root)
}

pub(super) fn workflow(text: &str) -> Option<Value> {
    if text.len() as u64 > super::MAX_BYTES {
        return None;
    }
    // Norway resolves anchors, aliases and built-in tags before visiting a
    // value. Probe the same syntax with their indicators replaced by '@',
    // which YAML reserves at node starts but permits inside scalar text.
    // Never use the substituted data for discovery.
    if text.contains(['&', '*', '!']) {
        let probe = text.replace(['&', '*', '!'], "@");
        serde_norway::from_str::<IgnoredAny>(&probe).ok()?;
    }
    let root = Node(24)
        .deserialize(serde_norway::Deserializer::from_str(text))
        .ok()?;
    root.get("jobs")?.as_object()?;
    Some(root)
}

// Enforce the depth limit while reading. Deserializing straight to a JSON
// object would also let duplicate keys silently replace earlier values.
#[derive(Clone, Copy)]
struct Node(u8);

impl<'de> DeserializeSeed<'de> for Node {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        let remaining = self
            .0
            .checked_sub(1)
            .ok_or_else(|| D::Error::custom("deep workflow"))?;
        de.deserialize_any(Node(remaining))
    }
}

impl<'de> Visitor<'de> for Node {
    type Value = Value;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("workflow data")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if key == "<<" || object.contains_key(&key) {
                return Err(A::Error::custom("merge or duplicate key"));
            }
            object.insert(key, map.next_value_seed(self)?);
        }
        Ok(Value::Object(object))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(self)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("nonfinite number"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_literals_including_shell_and_expression_syntax() {
        let text = r#"---
on:
  push:
    paths: ['**/*.rs', '!vendor/**']
jobs:
  ci:
    runs-on: ubuntu-latest
    if: ${{ !cancelled() && github.ref != 'main' }}
    steps:
      - run: |
          echo '&anchor *alias !!tag'
          test -f ok && echo "ready"
      - uses: actions/checkout@v4
        with: {ref: '010', fetch-depth: 2}
"#;
        let root = workflow(text).unwrap();
        assert_eq!(root["on"]["push"]["paths"][0], "**/*.rs");
        let steps = &root["jobs"]["ci"]["steps"];
        assert_eq!(
            steps[0]["run"],
            "echo '&anchor *alias !!tag'\ntest -f ok && echo \"ready\"\n"
        );
        assert_eq!(steps[1]["with"]["ref"], "010");
        assert_eq!(steps[1]["with"]["fetch-depth"], 2);
    }

    #[test]
    fn rejects_yaml_indirection_and_ambiguous_documents() {
        for input in [
            "jobs: &jobs {ci: {}}",
            "jobs: {ci: &job {}, other: *job}",
            "jobs: {ci: {steps: [*missing]}}",
            "jobs: !!map {ci: {}}",
            "jobs: {ci: {name: !!str test}}",
            "jobs: {ci: !custom {}}",
            "jobs: {ci: {<<: {name: merged}}}",
            "jobs: {ci: {name: a, 'name': b}}",
            "jobs: {}\n---\njobs: {}",
            "jobs: []",
            "jobs: {ci: [",
        ] {
            assert!(workflow(input).is_none(), "{input}");
        }
    }

    #[test]
    fn limits_size_and_depth_before_building_the_tree() {
        let nested = format!("jobs: {{ci: {}0{}}}", "[".repeat(200), "]".repeat(200));
        assert!(workflow(&nested).is_none());
        let large = format!(
            "jobs: {{}} #{}",
            "a".repeat(super::super::MAX_BYTES as usize)
        );
        assert!(workflow(&large).is_none());
    }
}
