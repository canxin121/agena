//! Bounded, lossless, schema-guided repair for common LLM tool-argument
//! serialization mistakes (e.g. stringified nested JSON objects/arrays or
//! stringified booleans/numbers).
//!
//! Callers MUST only adopt a repaired value if it subsequently passes strict
//! JSON Schema validation; otherwise the original validation error is returned.

use serde_json::{Map, Number, Value};

const MAX_DEPTH: usize = 32;
const MAX_VISITS: usize = 512;

struct Budget {
    visits: usize,
    changed: bool,
}

impl Budget {
    fn tick(&mut self) -> bool {
        if self.visits >= MAX_VISITS {
            return false;
        }
        self.visits += 1;
        true
    }
}

/// Attempt lossless, schema-guided repair on `input`.
/// Returns `Some(repaired)` only if at least one repair was applied.
pub(crate) fn repair_tool_input_against_schema(schema: &Value, input: &Value) -> Option<Value> {
    let mut budget = Budget {
        visits: 0,
        changed: false,
    };
    let repaired = repair_node(schema, schema, input, 0, &mut budget);
    budget.changed.then_some(repaired)
}

fn resolve_ref<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
    let mut current = schema;
    for _ in 0..8 {
        let Some(ref_str) = current.get("$ref").and_then(Value::as_str) else {
            return current;
        };
        let Some(pointer) = ref_str.strip_prefix('#') else {
            return current;
        };
        match root.pointer(pointer) {
            Some(target) => current = target,
            None => return current,
        }
    }
    current
}

fn expected_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(ty)) => vec![ty.as_str()],
        Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn single_non_null_branch<'a>(root: &'a Value, schema: &'a Value) -> Option<&'a Value> {
    for keyword in ["anyOf", "oneOf"] {
        let Some(branches) = schema.get(keyword).and_then(Value::as_array) else {
            continue;
        };
        let non_null: Vec<&Value> = branches
            .iter()
            .map(|b| resolve_ref(root, b))
            .filter(|b| b.get("type").and_then(Value::as_str) != Some("null"))
            .collect();
        if non_null.len() == 1 {
            return Some(non_null[0]);
        }
    }
    None
}

fn repair_node(
    root: &Value,
    schema: &Value,
    value: &Value,
    depth: usize,
    budget: &mut Budget,
) -> Value {
    if depth >= MAX_DEPTH || !budget.tick() {
        return value.clone();
    }
    let schema = resolve_ref(root, schema);
    let effective = if expected_types(schema).is_empty()
        && schema.get("properties").is_none()
        && schema.get("items").is_none()
    {
        single_non_null_branch(root, schema).unwrap_or(schema)
    } else {
        schema
    };

    let types = expected_types(effective);
    let allows_string = types.contains(&"string");

    // 1. Stringified object / array / scalar repair when string is NOT an allowed type.
    if let Value::String(raw) = value
        && !allows_string
    {
        let expects_object = types.contains(&"object") || effective.get("properties").is_some();
        let expects_array = types.contains(&"array") || effective.get("items").is_some();
        let expects_bool = types.contains(&"boolean");
        let expects_int = types.contains(&"integer");
        let expects_num = types.contains(&"number");

        if expects_object
            && let Ok(parsed @ Value::Object(_)) = agena_tool_api::parse_json_tolerant(raw.trim())
        {
            budget.changed = true;
            return repair_node(root, effective, &parsed, depth + 1, budget);
        }
        if expects_array
            && let Ok(parsed @ Value::Array(_)) = agena_tool_api::parse_json_tolerant(raw.trim())
        {
            budget.changed = true;
            return repair_node(root, effective, &parsed, depth + 1, budget);
        }
        if expects_bool {
            match raw.trim() {
                "true" => {
                    budget.changed = true;
                    return Value::Bool(true);
                }
                "false" => {
                    budget.changed = true;
                    return Value::Bool(false);
                }
                _ => {}
            }
        }
        if expects_int
            && let Ok(n) = raw.trim().parse::<i64>()
        {
            budget.changed = true;
            return Value::Number(Number::from(n));
        }
        if expects_num
            && let Ok(f) = raw.trim().parse::<f64>()
            && f.is_finite()
            && let Some(num) = Number::from_f64(f)
        {
            budget.changed = true;
            return Value::Number(num);
        }
    }

    // 2. Recurse into objects.
    if let Value::Object(map) = value {
        let props = effective.get("properties").and_then(Value::as_object);
        let additional = effective
            .get("additionalProperties")
            .filter(|v| v.is_object());
        if props.is_some() || additional.is_some() {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let child_schema = props
                    .and_then(|p| p.get(k))
                    .or(additional);
                if let Some(child_schema) = child_schema {
                    out.insert(k.clone(), repair_node(root, child_schema, v, depth + 1, budget));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            return Value::Object(out);
        }
    }

    // 3. Recurse into arrays.
    if let Value::Array(items) = value
        && let Some(item_schema) = effective.get("items").filter(|v| v.is_object())
    {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(repair_node(root, item_schema, item, depth + 1, budget));
        }
        return Value::Array(out);
    }

    value.clone()
}

#[cfg(test)]
mod tests {
    use super::repair_tool_input_against_schema;
    use serde_json::json;

    #[test]
    fn repairs_stringified_nested_array_object_and_scalars() {
        let schema = json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "line": { "type": "integer" },
                            "text": { "type": "string" }
                        }
                    }
                },
                "replace_all": { "type": "boolean" },
                "limit": { "type": "integer" },
                "options": {
                    "type": "object",
                    "properties": {
                        "dry_run": { "type": "boolean" }
                    }
                }
            }
        });
        let input = json!({
            "edits": "[{\"line\":\"12\",\"text\":\"hello\"}]",
            "replace_all": "true",
            "limit": "50",
            "options": "{\"dry_run\":\"false\"}"
        });
        let repaired = repair_tool_input_against_schema(&schema, &input).unwrap();
        assert_eq!(
            repaired,
            json!({
                "edits": [{"line": 12, "text": "hello"}],
                "replace_all": true,
                "limit": 50,
                "options": {"dry_run": false}
            })
        );
    }

    #[test]
    fn never_coerces_when_string_is_allowed_by_schema() {
        let schema = json!({
            "type": "object",
            "properties": {
                "payload": { "type": ["string", "object"] },
                "id": { "type": "string" }
            }
        });
        let input = json!({
            "payload": "{\"a\":1}",
            "id": "123456789012345678"
        });
        assert!(repair_tool_input_against_schema(&schema, &input).is_none());
    }

    #[test]
    fn resolves_local_refs_and_nullable_anyof() {
        let schema = json!({
            "$defs": {
                "Item": {
                    "type": "object",
                    "properties": { "count": { "type": "integer" } }
                }
            },
            "type": "object",
            "properties": {
                "item": {
                    "anyOf": [
                        { "$ref": "#/$defs/Item" },
                        { "type": "null" }
                    ]
                }
            }
        });
        let input = json!({ "item": "{\"count\":\"7\"}" });
        let repaired = repair_tool_input_against_schema(&schema, &input).unwrap();
        assert_eq!(repaired, json!({ "item": { "count": 7 } }));
    }
}
