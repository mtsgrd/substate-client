//! Untrusted JSON, or YAML read through the same data model, as a value.
//! Deserializing straight to a value would let a repeated key silently
//! replace the first, and would build a tree of any depth before anything
//! could measure it.
use crate::keys::MAX_VALUE_DEPTH;
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

/// A signed write's value. The typed envelope already rejects duplicate
/// fields: this applies the same rule inside the value before a write can
/// be reduced to a receipt.
pub(super) fn decode<'de, D: Deserializer<'de>>(input: D) -> Result<Value, D::Error> {
    strict(input, MAX_VALUE_DEPTH)
}

/// A value with at most `depth` arrays and objects nested in each other,
/// refusing a repeated object key and a number JSON cannot hold.
pub fn strict<'de, D: Deserializer<'de>>(input: D, depth: usize) -> Result<Value, D::Error> {
    Node(depth).deserialize(input)
}

#[derive(Clone, Copy)]
struct Node(usize);

impl Node {
    fn child<E: Error>(self) -> Result<Self, E> {
        self.0
            .checked_sub(1)
            .map(Self)
            .ok_or_else(|| E::custom("value too deep"))
    }
}

impl<'de> DeserializeSeed<'de> for Node {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Value, D::Error> {
        input.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Node {
    type Value = Value;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a value with unique object keys")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let child = self.child()?;
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(A::Error::custom("duplicate object key"));
            }
            fields.insert(key, map.next_value_seed(child)?);
        }
        Ok(Value::Object(fields))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let child = self.child()?;
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(child)? {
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
        if !value.is_finite() {
            return Err(E::custom("nonfinite number"));
        }
        Ok(value.into())
    }
}
