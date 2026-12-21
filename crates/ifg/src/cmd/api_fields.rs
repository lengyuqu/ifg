//! Field parsing for `ifg api`: `-f/--field` remains a flat string map, while
//! `-F/--typed-field` adds boolean/integer/null conversion, `@file`/`@-`
//! values, and `key[sub]=value` / `key[]=value` nesting.
//!
//! Rules:
//! * duplicate keys, duplicate leaf assignments and container/scalar type
//!   conflicts are usage errors before any request is sent;
//! * GET/HEAD fields are query text only; nested objects and arrays are
//!   rejected for GET, and typed scalars become `true`/`false`, decimal
//!   integers, `null`, or the string/file text;
//! * non-GET fields build one JSON object; `@file` and `@-` always produce
//!   strings (their contents are not re-parsed), while literal typed values
//!   convert `true`/`false`/`null` and base-10 integers (i64) only.

use std::collections::BTreeSet;

use ifg_client::Method;
use serde_json::{Map, Value};

use crate::error::AppError;

#[derive(Debug, Clone)]
pub struct RawField {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub enum TypedValue {
    Literal(String),
    File(String),
    Stdin,
}

#[derive(Debug, Clone)]
pub struct TypedFieldDef {
    pub path: Vec<String>,
    pub value: Option<TypedValue>,
}

#[derive(Debug, Default)]
pub struct BuiltFields {
    pub body: Option<Value>,
    pub query: Vec<(String, String)>,
}

pub fn parse_raw_fields(fields: &[String]) -> Result<Vec<RawField>, AppError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(fields.len());
    for raw in fields {
        let (key, value) = raw
            .split_once('=')
            .ok_or_else(|| AppError::Usage("invalid field, expected KEY=VALUE".to_string()))?;
        if key.is_empty() {
            return Err(AppError::Usage(
                "invalid field: the key must not be empty".into(),
            ));
        }
        if key.chars().any(char::is_control) {
            return Err(AppError::Usage(
                "invalid field: keys must not contain control characters".into(),
            ));
        }
        if !seen.insert(key.to_string()) {
            return Err(AppError::Usage(format!(
                "duplicate field '{key}': give each key once"
            )));
        }
        out.push(RawField {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(out)
}

pub fn parse_typed_defs(fields: &[String]) -> Result<Vec<TypedFieldDef>, AppError> {
    fields.iter().map(|raw| parse_typed_def(raw)).collect()
}

fn parse_typed_def(raw: &str) -> Result<TypedFieldDef, AppError> {
    let mut stack: Vec<String> = Vec::new();
    let mut bracket_start: Option<usize> = None;
    let mut value_start: Option<usize> = None;
    for (index, ch) in raw.char_indices() {
        match ch {
            '[' => {
                if bracket_start.is_some() {
                    return Err(AppError::Usage(
                        "invalid typed field: nested '[' is not allowed".into(),
                    ));
                }
                if stack.is_empty() {
                    stack.push(raw[..index].to_string());
                }
                bracket_start = Some(index + 1);
            }
            ']' => {
                let start = bracket_start
                    .take()
                    .ok_or_else(|| AppError::Usage("invalid typed field: unmatched ']'".into()))?;
                stack.push(raw[start..index].to_string());
            }
            '=' => {
                if bracket_start.is_some() {
                    return Err(AppError::Usage(
                        "invalid typed field: unclosed '[' in key".into(),
                    ));
                }
                if stack.is_empty() {
                    stack.push(raw[..index].to_string());
                }
                value_start = Some(index + 1);
                break;
            }
            _ => {}
        }
    }
    if bracket_start.is_some() {
        return Err(AppError::Usage(
            "invalid typed field: unclosed '[' in key".into(),
        ));
    }
    if stack.is_empty() {
        return Err(AppError::Usage(
            "invalid typed field, expected KEY=VALUE".into(),
        ));
    }
    if stack[0].is_empty() {
        return Err(AppError::Usage(
            "invalid typed field: the key must not be empty".into(),
        ));
    }
    let mut seen_markers = false;
    for segment in &stack {
        if segment.chars().any(char::is_control) {
            return Err(AppError::Usage(
                "invalid typed field: keys must not contain control characters".into(),
            ));
        }
        if segment.is_empty() {
            seen_markers = true;
        }
    }
    let value = match value_start {
        Some(start) => {
            let text = &raw[start..];
            if let Some(rest) = text.strip_prefix('@') {
                if rest.is_empty() {
                    return Err(AppError::Usage(
                        "invalid typed field: '@' must be followed by a file path or '-'".into(),
                    ));
                }
                if rest == "-" {
                    Some(TypedValue::Stdin)
                } else {
                    if rest.chars().any(char::is_control) {
                        return Err(AppError::Usage(
                            "invalid typed field: file paths must not contain control characters"
                                .into(),
                        ));
                    }
                    Some(TypedValue::File(rest.to_string()))
                }
            } else {
                Some(TypedValue::Literal(text.to_string()))
            }
        }
        None => {
            // Only `key[]` without a value is allowed (empty array).
            if stack.last().is_some_and(String::is_empty) {
                if seen_markers && stack.iter().rev().take_while(|s| s.is_empty()).count() > 1 {
                    return Err(AppError::Usage(
                        "invalid typed field: only one trailing [] may omit a value".into(),
                    ));
                }
                None
            } else {
                return Err(AppError::Usage(
                    "invalid typed field: expected KEY=VALUE (only key[] may omit =VALUE)".into(),
                ));
            }
        }
    };
    Ok(TypedFieldDef { path: stack, value })
}

pub fn count_stdin_typed(fields: &[String]) -> usize {
    fields
        .iter()
        .filter(|raw| raw.split_once('=').is_some_and(|(_, value)| value == "@-"))
        .count()
}

pub fn validate_typed_for_method(defs: &[TypedFieldDef], method: &Method) -> Result<(), AppError> {
    if method == Method::GET {
        for def in defs {
            if def.path.len() != 1 {
                return Err(AppError::Usage(format!(
                    "field '{}' is a nested object or array; --typed-field containers are only supported in JSON request bodies, not GET query parameters",
                    display_key(def)
                )));
            }
        }
    }
    Ok(())
}

/// Check duplicate keys, container/scalar conflicts and nesting shape without
/// reading any file or stdin. This makes invalid combinations fail before any
/// input is consumed.
pub fn validate_structure(
    raw: &[RawField],
    typed: &[TypedFieldDef],
    method: &Method,
) -> Result<(), AppError> {
    if method == Method::GET {
        let mut seen = BTreeSet::new();
        for field in raw {
            if !seen.insert(field.key.clone()) {
                return Err(AppError::Usage(format!(
                    "duplicate field '{}': give each key once",
                    field.key
                )));
            }
        }
        for def in typed {
            let key = display_key(def);
            if !seen.insert(key.clone()) {
                return Err(AppError::Usage(format!(
                    "duplicate field '{key}': give each key once"
                )));
            }
        }
        return Ok(());
    }
    let mut params = Map::new();
    for field in raw {
        if params.contains_key(&field.key) {
            return Err(AppError::Usage(format!(
                "duplicate field '{}': give each key once",
                field.key
            )));
        }
        params.insert(field.key.clone(), Value::String(String::new()));
    }
    for def in typed {
        let dummy = def.value.as_ref().map(|_| Value::String(String::new()));
        insert_typed(&mut params, def, dummy)?;
    }
    Ok(())
}

fn display_key(def: &TypedFieldDef) -> String {
    let mut out = def.path.first().cloned().unwrap_or_default();
    for segment in def.path.iter().skip(1) {
        if segment.is_empty() {
            out.push_str("[]");
        } else {
            out.push('[');
            out.push_str(segment);
            out.push(']');
        }
    }
    out
}

/// Read values (files/stdin) and build either query pairs or a JSON body.
pub fn build_fields(
    raw: &[RawField],
    typed: &[TypedFieldDef],
    method: &Method,
) -> Result<BuiltFields, AppError> {
    if method == Method::GET {
        let mut seen = BTreeSet::new();
        let mut query = Vec::new();
        for field in raw {
            seen.insert(field.key.clone());
            query.push((field.key.clone(), field.value.clone()));
        }
        for def in typed {
            let key = display_key(def);
            if !seen.insert(key.clone()) {
                return Err(AppError::Usage(format!(
                    "duplicate field '{key}': give each key once"
                )));
            }
            let value = read_typed_value(&def.value)?;
            let text = match value {
                Value::String(text) => text,
                Value::Bool(flag) => flag.to_string(),
                Value::Number(number) => number.to_string(),
                Value::Null => "null".to_string(),
                _ => unreachable!("nested containers are rejected for GET"),
            };
            query.push((key, text));
        }
        return Ok(BuiltFields { body: None, query });
    }

    let mut params = Map::new();
    for field in raw {
        if params.contains_key(&field.key) {
            return Err(AppError::Usage(format!(
                "duplicate field '{}': give each key once",
                field.key
            )));
        }
        params.insert(field.key.clone(), Value::String(field.value.clone()));
    }
    for def in typed {
        let value = match &def.value {
            Some(_) => Some(read_typed_value(&def.value)?),
            None => None,
        };
        insert_typed(&mut params, def, value)?;
    }
    let body = if raw.is_empty() && typed.is_empty() {
        None
    } else {
        Some(Value::Object(params))
    };
    Ok(BuiltFields {
        body,
        query: Vec::new(),
    })
}

fn read_typed_value(value: &Option<TypedValue>) -> Result<Value, AppError> {
    match value {
        None => Ok(Value::Null),
        Some(TypedValue::Literal(text)) => Ok(magic_literal(text)),
        Some(TypedValue::File(path)) => {
            let text = super::read_input(path, "field")?;
            Ok(Value::String(text))
        }
        Some(TypedValue::Stdin) => {
            let text = super::read_input("-", "field")?;
            Ok(Value::String(text))
        }
    }
}

pub fn magic_literal(text: &str) -> Value {
    match text {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" => Value::Null,
        _ => match text.parse::<i64>() {
            Ok(number) => Value::Number(number.into()),
            Err(_) => Value::String(text.to_string()),
        },
    }
}

fn insert_typed(
    params: &mut Map<String, Value>,
    def: &TypedFieldDef,
    value: Option<Value>,
) -> Result<(), AppError> {
    let key = display_key(def);
    let mut dest: &mut Map<String, Value> = params;
    let mut is_array = false;
    let mut subkey = String::new();
    for segment in &def.path {
        if segment.is_empty() {
            is_array = true;
            continue;
        }
        if !subkey.is_empty() {
            if is_array {
                dest = add_params_slice(dest, &subkey, segment, &key)?;
                is_array = false;
            } else {
                dest = add_params_map(dest, &subkey, &key)?;
            }
        }
        subkey = segment.clone();
    }
    if subkey.is_empty() {
        return Err(AppError::Usage(format!(
            "invalid typed field '{key}': missing key name"
        )));
    }
    if is_array {
        match value {
            None => {
                if dest.contains_key(&subkey) {
                    return Err(AppError::Usage(format!(
                        "duplicate field '{key}': conflicts with an existing value"
                    )));
                }
                dest.insert(subkey, Value::Array(Vec::new()));
            }
            Some(item) => match dest.get_mut(&subkey) {
                Some(Value::Array(items)) => items.push(item),
                Some(_) => {
                    return Err(AppError::Usage(format!(
                        "field type conflict at '{key}': expected an array"
                    )))
                }
                None => {
                    dest.insert(subkey, Value::Array(vec![item]));
                }
            },
        }
    } else {
        if dest.contains_key(&subkey) {
            return Err(AppError::Usage(format!(
                "duplicate field '{key}': conflicts with an existing value"
            )));
        }
        let item = value.ok_or_else(|| {
            AppError::Usage(format!("invalid typed field '{key}': missing value"))
        })?;
        dest.insert(subkey, item);
    }
    Ok(())
}

fn add_params_map<'a>(
    map: &'a mut Map<String, Value>,
    key: &str,
    display: &str,
) -> Result<&'a mut Map<String, Value>, AppError> {
    if !map.contains_key(key) {
        map.insert(key.to_string(), Value::Object(Map::new()));
    }
    match map.get_mut(key).unwrap() {
        Value::Object(child) => Ok(child),
        _ => Err(AppError::Usage(format!(
            "field type conflict at '{display}': '{key}' is not an object"
        ))),
    }
}

fn add_params_slice<'a>(
    map: &'a mut Map<String, Value>,
    key: &str,
    new_key: &str,
    display: &str,
) -> Result<&'a mut Map<String, Value>, AppError> {
    if !map.contains_key(key) {
        map.insert(
            key.to_string(),
            Value::Array(vec![Value::Object(Map::new())]),
        );
    }
    let array = match map.get_mut(key).unwrap() {
        Value::Array(items) => items,
        _ => {
            return Err(AppError::Usage(format!(
                "field type conflict at '{display}': '{key}' is not an array"
            )))
        }
    };
    let reuse = match array.last() {
        Some(Value::Object(last)) => match last.get(new_key) {
            None => true,
            Some(Value::Array(_)) => true,
            Some(_) => false,
        },
        _ => false,
    };
    if !reuse {
        array.push(Value::Object(Map::new()));
    }
    match array.last_mut() {
        Some(Value::Object(last)) => Ok(last),
        _ => unreachable!("array entries created here are objects"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(post: bool, raw: &[&str], typed: &[&str]) -> Result<BuiltFields, AppError> {
        let raw = raw.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let typed = typed.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let raw = parse_raw_fields(&raw)?;
        let definitions = parse_typed_defs(&typed)?;
        let method = if post { Method::POST } else { Method::GET };
        validate_typed_for_method(&definitions, &method)?;
        build_fields(&raw, &definitions, &method)
    }

    #[test]
    fn magic_values_and_nesting_follow_documented_rules() {
        let built = build(
            true,
            &["raw=42"],
            &[
                "count=42",
                "flag=false",
                "nothing=null",
                "float=1.5",
                "user[age]=30",
                "labels[]=a",
                "labels[]=b",
                "empty[]",
            ],
        )
        .unwrap();
        assert_eq!(
            built.body.unwrap(),
            serde_json::json!({
                "raw": "42",
                "count": 42,
                "flag": false,
                "nothing": null,
                "float": "1.5",
                "user": {"age": 30},
                "labels": ["a", "b"],
                "empty": []
            })
        );
    }

    #[test]
    fn array_of_objects_matches_gh_like_reuse() {
        let built = build(
            true,
            &[],
            &[
                "properties[][property_name]=environment",
                "properties[][default_value]=production",
                "properties[][allowed_values][]=staging",
                "properties[][allowed_values][]=production",
                "items[][name]=one",
                "items[][name]=two",
            ],
        )
        .unwrap();
        assert_eq!(
            built.body.unwrap(),
            serde_json::json!({
                "properties": [{
                    "property_name": "environment",
                    "default_value": "production",
                    "allowed_values": ["staging", "production"]
                }],
                "items": [{"name": "one"}, {"name": "two"}]
            })
        );
    }

    #[test]
    fn get_uses_text_values_and_rejects_containers() {
        let built = build(false, &["q=a b"], &["page=2", "open=true", "nothing=null"]).unwrap();
        assert_eq!(
            built.query,
            vec![
                ("q".into(), "a b".into()),
                ("page".into(), "2".into()),
                ("open".into(), "true".into()),
                ("nothing".into(), "null".into()),
            ]
        );
        assert!(build(false, &[], &["user[age]=30"]).is_err());
        assert!(build(false, &[], &["labels[]=a"]).is_err());
        assert!(build(false, &[], &["empty[]"]).is_err());
    }

    #[test]
    fn conflicts_and_bad_syntax_are_rejected() {
        for (raw, typed) in [
            (vec!["a=1"], vec!["a=2"]),
            (vec![], vec!["a=1", "a=2"]),
            (vec![], vec!["a=1", "a[b]=2"]),
            (vec![], vec!["a=1", "a[]=2"]),
            (vec![], vec!["a[]=1", "a[b]=2"]),
            (vec![], vec!["a[b]=1", "a[b]=2"]),
            (vec![], vec!["a[]=1", "a[]"]),
            (vec![], vec!["a"]),
            (vec![], vec!["a[=1"]),
            (vec![], vec!["a]=1"]),
            (vec![], vec!["=1"]),
            (vec![], vec!["a=@"]),
        ] {
            assert!(
                build(true, &raw, &typed).is_err(),
                "raw={raw:?} typed={typed:?}"
            );
        }
    }

    #[test]
    fn structural_validation_finds_conflicts_without_values() {
        let typed = vec![
            parse_typed_def("a=@-").unwrap(),
            parse_typed_def("a[b]=1").unwrap(),
        ];
        let raw = Vec::new();
        assert!(validate_structure(&raw, &typed, &Method::POST).is_err());
        let typed = vec![parse_typed_def("a=@-").unwrap()];
        assert!(validate_structure(&raw, &typed, &Method::POST).is_ok());
        let raw = vec![RawField {
            key: "a".into(),
            value: String::new(),
        }];
        let typed = vec![parse_typed_def("a=@-").unwrap()];
        assert!(validate_structure(&raw, &typed, &Method::POST).is_err());
    }

    #[test]
    fn keys_with_values_never_appear_in_errors() {
        let error = build(true, &[], &["a=secret_value", "a=other"]).unwrap_err();
        assert!(!error.to_string().contains("secret_value"), "{error}");
    }
}
