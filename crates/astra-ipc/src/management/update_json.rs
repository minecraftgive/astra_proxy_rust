//! The v2 boundary keeps 64-bit update counters lossless without changing persisted journals.
use serde::{Deserialize, Deserializer, Serializer};
use serde_json::Value;

fn counter(key: &str) -> bool {
    matches!(key, "updated_at_ms" | "observed_at_ms")
}

fn transform(value: Value, key: &str, encode: bool) -> Value {
    match value {
        Value::Number(n) if encode && counter(key) => Value::String(n.to_string()),
        Value::String(s) if !encode && counter(key) => s
            .parse::<u64>()
            .map(|n| Value::Number(n.into()))
            .unwrap_or(Value::String(s)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|v| transform(v, key, encode))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(k, v)| {
                    let v = transform(v, &k, encode);
                    (k, v)
                })
                .collect(),
        ),
        other => other,
    }
}

pub fn serialize<S: Serializer>(
    value: &crate::management::updates::UpdateStatus,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::Serialize;
    transform(
        serde_json::to_value(value).map_err(serde::ser::Error::custom)?,
        "",
        true,
    )
    .serialize(serializer)
}

pub fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Box<crate::management::updates::UpdateStatus>, D::Error> {
    serde_json::from_value(transform(Value::deserialize(deserializer)?, "", false))
        .map_err(serde::de::Error::custom)
}

#[cfg(test)]
#[path = "test/update_json_test.rs"]
mod tests;
