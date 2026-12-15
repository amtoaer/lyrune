//! QQ 响应的字段兼容与历史层级查找规则。
//!
//! 多键读取先选首个存在的键，再转换；null/错误类型不会继续尝试后面的别名。
//! 递归查找则按当前 JSON 对象遍历顺序匹配，忽略大小写并优先当前层。
//! 尚无足够响应样本证明层级和别名互斥，因此保留这些不同规则。
use serde::{Deserialize, Deserializer};
use serde_json::Value;

pub(super) fn first_field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let object = value.as_object()?;
    keys.iter().find_map(|key| object.get(*key))
}

pub(super) fn string_field(value: &Value, keys: &[&str]) -> Option<String> {
    value_to_string(first_field(value, keys)?)
}

pub(super) fn integer_field(value: &Value, keys: &[&str]) -> Option<u64> {
    integer_value(first_field(value, keys)?)
}

pub(super) fn integer_value(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(value) => value.parse().ok(),
        _ => None,
    }
}

pub(super) fn bool_field(value: &Value, keys: &[&str]) -> Option<bool> {
    bool_value(first_field(value, keys)?)
}

pub(super) fn bool_value(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Number(value) => value.as_u64().map(|value| value != 0),
        Value::String(value) => match value.as_str() {
            "1" | "true" | "TRUE" => Some(true),
            "0" | "false" | "FALSE" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn value_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

pub(super) fn find_array_recursively<'a>(
    value: &'a Value,
    keys: &[&str],
) -> Option<&'a Vec<Value>> {
    match value {
        Value::Object(object) => object
            .iter()
            .find_map(|(key, value)| {
                keys.iter()
                    .any(|candidate| key.eq_ignore_ascii_case(candidate))
                    .then(|| value.as_array())
                    .flatten()
            })
            .or_else(|| {
                object
                    .values()
                    .find_map(|value| find_array_recursively(value, keys))
            }),
        Value::Array(values) => values
            .iter()
            .find_map(|value| find_array_recursively(value, keys)),
        _ => None,
    }
}

pub(super) fn find_object_recursively<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    match value {
        Value::Object(object) => object
            .iter()
            .find_map(|(key, value)| {
                (value.is_object()
                    && keys
                        .iter()
                        .any(|candidate| key.eq_ignore_ascii_case(candidate)))
                .then_some(value)
            })
            .or_else(|| {
                object
                    .values()
                    .find_map(|value| find_object_recursively(value, keys))
            }),
        Value::Array(values) => values
            .iter()
            .find_map(|value| find_object_recursively(value, keys)),
        _ => None,
    }
}

pub(super) fn find_string_recursively(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(object) => find_string_in_object(value, keys).or_else(|| {
            object
                .values()
                .find_map(|value| find_string_recursively(value, keys))
        }),
        Value::Array(values) => values
            .iter()
            .find_map(|value| find_string_recursively(value, keys)),
        _ => None,
    }
}

pub(super) fn find_string_in_object(value: &Value, keys: &[&str]) -> Option<String> {
    value.as_object()?.iter().find_map(|(key, value)| {
        keys.iter()
            .any(|candidate| key.eq_ignore_ascii_case(candidate))
            .then(|| value_to_string(value))
            .flatten()
    })
}

// 这些转换沿用字段读取规则：非法类型视为缺失，数字/字符串保持原有兼容范围。
pub(super) fn optional_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(text) => Some(text),
        value => value_to_string(&value),
    })
}

pub(super) fn optional_integer<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(integer_value(&value))
}
