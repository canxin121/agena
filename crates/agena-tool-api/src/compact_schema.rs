//! Compact IDL schema renderer for high-density, lossless model tool contracts.
//!
//! Converts JSON Schema into a concise, code-native IDL without raw JSON syntax
//! boilerplate, internal `x-agena-*` metadata, or whitespace-guard regexes, while
//! preserving requiredness, enums, defaults, bounds, nested objects, unions, and
//! `$ref` definitions.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value};

const MAX_SCHEMA_DEPTH: usize = 5;
const MAX_DOC_COMMENT_CHARS: usize = 120;

/// Renders a JSON Schema into a compact, high-density IDL representation.
///
/// The original JSON Schema remains authoritative for server-side validation;
/// this representation is optimized for LLM comprehension and minimal token cost.
pub fn render_compact_idl(schema: &Value) -> String {
    let ref_counts = count_local_refs(schema);
    let mut ctx = RenderCtx {
        root: schema,
        ref_counts,
        visiting: HashSet::new(),
        hoisted_order: Vec::new(),
        hoisted_bodies: HashMap::new(),
        hoisted_names: HashMap::new(),
        used_type_names: HashSet::new(),
    };

    let body = ctx.render_root(schema);
    if ctx.hoisted_order.is_empty() {
        return body;
    }

    let mut out = String::new();
    for pointer in &ctx.hoisted_order {
        if let (Some(name), Some(def)) = (
            ctx.hoisted_names.get(pointer),
            ctx.hoisted_bodies.get(pointer),
        ) {
            out.push_str(&format!("type {name} = {def}\n"));
        }
    }
    out.push_str(&body);
    out
}

struct RenderCtx<'a> {
    root: &'a Value,
    ref_counts: HashMap<String, usize>,
    visiting: HashSet<String>,
    hoisted_order: Vec<String>,
    hoisted_bodies: HashMap<String, String>,
    hoisted_names: HashMap<String, String>,
    used_type_names: HashSet<String>,
}

impl<'a> RenderCtx<'a> {
    fn render_root(&mut self, schema: &Value) -> String {
        let Some(obj) = schema.as_object() else {
            return self.render_node(schema, 0, false);
        };

        // Top-level object with properties renders without redundant outer braces.
        if is_plain_object_with_props(obj) {
            return self.render_object_body(obj, 0);
        }

        // Top-level union renders each variant on its own line separated by `| `.
        if let Some(variants) = union_variants(obj) {
            return self.render_top_level_union(variants, obj);
        }

        self.render_node(schema, 0, false)
    }

    fn render_top_level_union(&mut self, variants: &[Value], parent: &Map<String, Value>) -> String {
        let mut rendered = Vec::with_capacity(variants.len());
        for variant in variants {
            let desc = short_doc_comment(variant);
            let ty = self.render_node(variant, 0, false);
            let entry = match desc {
                Some(comment) if !ty.contains('\n') => format!("{ty} # {comment}"),
                Some(comment) => format!("# {comment}\n{ty}"),
                None => ty,
            };
            if !rendered.contains(&entry) {
                rendered.push(entry);
            }
        }
        let mut out = rendered.join("\n| ");
        append_object_relations(parent, 0, &mut out);
        out
    }

    fn render_node(&mut self, node: &Value, depth: usize, elide_null: bool) -> String {
        if let Some(boolean) = node.as_bool() {
            return if boolean { "any" } else { "never" }.to_owned();
        }
        let Some(obj) = node.as_object() else {
            return "any".to_owned();
        };

        // `$ref` handling: hoist recursive or multi-use complex refs; inline simple/single-use refs.
        if let Some(reference) = obj.get("$ref").and_then(Value::as_str) {
            let base = self.render_ref(reference, depth, elide_null);
            return append_default_and_constraints(base, obj, None);
        }

        if let Some(const_val) = obj.get("const") {
            return format_literal(const_val);
        }

        if let Some(variants) = obj.get("enum").and_then(Value::as_array)
            && !variants.is_empty()
        {
            let mut items = Vec::with_capacity(variants.len());
            for v in variants {
                if elide_null && v.is_null() {
                    continue;
                }
                items.push(format_literal(v));
            }
            let base = if items.is_empty() {
                "never".to_owned()
            } else {
                items.join("|")
            };
            return append_default_and_constraints(base, obj, None);
        }

        if let Some(variants) = union_variants(obj) {
            let non_null: Vec<&Value> = variants
                .iter()
                .filter(|v| !(elide_null && is_null_schema(v)))
                .collect();
            if non_null.len() == 1 {
                let base = self.render_node(non_null[0], depth, elide_null);
                return append_default_and_constraints(base, obj, None);
            }
            let mut parts = Vec::with_capacity(non_null.len());
            for variant in non_null {
                let rendered = self.render_node(variant, depth, false);
                if !parts.contains(&rendered) {
                    parts.push(rendered);
                }
            }
            let sep = if parts.iter().any(|p| p.contains('\n') || p.contains(' ')) {
                " | "
            } else {
                "|"
            };
            let base = if parts.is_empty() {
                "never".to_owned()
            } else {
                parts.join(sep)
            };
            return append_default_and_constraints(base, obj, None);
        }

        if let Some(members) = obj.get("allOf").and_then(Value::as_array)
            && !members.is_empty()
        {
            let mut parts = Vec::with_capacity(members.len());
            for member in members {
                let rendered = self.render_node(member, depth, elide_null);
                if !parts.contains(&rendered) {
                    parts.push(rendered);
                }
            }
            return append_default_and_constraints(parts.join(" & "), obj, None);
        }

        if let Some(ty) = obj.get("type") {
            match ty {
                Value::String(name) => {
                    let base = self.render_typed_node(name, obj, depth);
                    return append_default_and_constraints(base, obj, Some(name.as_str()));
                }
                Value::Array(types) => {
                    let mut nullable = false;
                    let mut parts = Vec::new();
                    let mut primary_type = None;
                    for item in types {
                        let Some(name) = item.as_str() else {
                            continue;
                        };
                        if name == "null" {
                            nullable = true;
                            continue;
                        }
                        if primary_type.is_none() {
                            primary_type = Some(name);
                        }
                        let rendered = self.render_typed_node(name, obj, depth);
                        if !parts.contains(&rendered) {
                            parts.push(rendered);
                        }
                    }
                    if nullable && !elide_null {
                        parts.push("null".to_owned());
                    }
                    if !parts.is_empty() {
                        let base = parts.join("|");
                        return append_default_and_constraints(base, obj, primary_type);
                    }
                }
                _ => {}
            }
        }

        if obj.contains_key("properties") || obj.contains_key("additionalProperties") {
            let base = self.render_object_braced(obj, depth);
            return append_default_and_constraints(base, obj, Some("object"));
        }
        if obj.contains_key("items") {
            let base = self.render_array_node(obj, depth);
            return append_default_and_constraints(base, obj, Some("array"));
        }

        append_default_and_constraints("any".to_owned(), obj, None)
    }

    fn render_ref(&mut self, reference: &str, depth: usize, elide_null: bool) -> String {
        let Some(pointer) = reference.strip_prefix('#') else {
            return "any".to_owned();
        };
        let short_name = sanitize_type_name(pointer.rsplit('/').next().unwrap_or("Ref"));

        if let Some(name) = self.hoisted_names.get(reference) {
            return name.clone();
        }
        if !self.visiting.insert(reference.to_owned()) {
            // Recursive reference: ensure it gets hoisted with a stable name.
            let name = self.allocate_type_name(reference, &short_name);
            return name;
        }

        let target = self.root.pointer(pointer);
        let should_hoist = target.is_some_and(|t| {
            let count = self.ref_counts.get(reference).copied().unwrap_or(0);
            is_complex_schema(t) && (count >= 2 || references_self(t, reference, self.root))
        });

        let result = if let Some(target) = target {
            if should_hoist {
                let name = self.allocate_type_name(reference, &short_name);
                let body = self.render_node(target, 0, false);
                self.hoisted_bodies.insert(reference.to_owned(), body);
                name
            } else {
                self.render_node(target, depth, elide_null)
            }
        } else {
            short_name
        };

        self.visiting.remove(reference);
        result
    }

    fn allocate_type_name(&mut self, reference: &str, base: &str) -> String {
        if let Some(existing) = self.hoisted_names.get(reference) {
            return existing.clone();
        }
        let mut candidate = base.to_owned();
        let mut suffix = 2usize;
        while !self.used_type_names.insert(candidate.clone()) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        self.hoisted_names
            .insert(reference.to_owned(), candidate.clone());
        self.hoisted_order.push(reference.to_owned());
        candidate
    }

    fn render_typed_node(
        &mut self,
        type_name: &str,
        obj: &Map<String, Value>,
        depth: usize,
    ) -> String {
        match type_name {
            "object" => self.render_object_braced(obj, depth),
            "array" => self.render_array_node(obj, depth),
            "string" => "str".to_owned(),
            "integer" => "int".to_owned(),
            "number" => "num".to_owned(),
            "boolean" => "bool".to_owned(),
            "null" => "null".to_owned(),
            other => other.to_owned(),
        }
    }

    fn render_array_node(&mut self, obj: &Map<String, Value>, depth: usize) -> String {
        let elem = match obj.get("items") {
            Some(items) => self.render_node(items, depth, false),
            None => "any".to_owned(),
        };
        let wrapped = if (elem.contains('|') || elem.contains('&'))
            && !elem.starts_with('{')
            && !elem.starts_with('(')
        {
            format!("({elem})")
        } else {
            elem
        };
        let bounds = format_bounds(
            obj.get("minItems").and_then(Value::as_u64),
            obj.get("maxItems").and_then(Value::as_u64),
        );
        match bounds {
            Some(b) => format!("{wrapped}[{b}]"),
            None => format!("{wrapped}[]"),
        }
    }

    fn render_object_braced(&mut self, obj: &Map<String, Value>, depth: usize) -> String {
        let props = obj.get("properties").and_then(Value::as_object);
        let has_props = props.is_some_and(|map| !map.is_empty());

        if !has_props {
            return match obj.get("additionalProperties") {
                Some(Value::Bool(true)) => "map<str, any>".to_owned(),
                Some(schema @ Value::Object(_)) => {
                    let value_ty = self.render_node(schema, depth, false);
                    format!("map<str, {value_ty}>")
                }
                _ => "{}".to_owned(),
            };
        }

        if depth >= MAX_SCHEMA_DEPTH {
            return "{...}".to_owned();
        }

        let body = self.render_object_body(obj, depth + 1);
        let close_pad = "  ".repeat(depth);
        format!("{{\n{body}\n{close_pad}}}")
    }

    fn render_object_body(&mut self, obj: &Map<String, Value>, indent: usize) -> String {
        let props = obj
            .get("properties")
            .and_then(Value::as_object)
            .expect("caller verified non-empty properties");
        let required: HashSet<&str> = obj
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        // Sort: required fields first, then x-agena-order if present, then key name.
        let mut keys: Vec<&String> = props.keys().collect();
        keys.sort_by(|left, right| {
            let left_req = required.contains(left.as_str());
            let right_req = required.contains(right.as_str());
            right_req
                .cmp(&left_req)
                .then_with(|| schema_order(&props[*left]).cmp(&schema_order(&props[*right])))
                .then_with(|| left.cmp(right))
        });

        let pad = "  ".repeat(indent);
        let mut lines = Vec::with_capacity(keys.len() + 2);
        for key in keys {
            let field_schema = &props[key];
            let is_required = required.contains(key.as_str());
            let opt = if is_required { "" } else { "?" };
            let ty = self.render_node(field_schema, indent, !is_required);
            let key_repr = format_key(key);
            let doc = if indent <= 1 {
                short_doc_comment(field_schema)
            } else {
                None
            };
            match doc {
                Some(comment) if !ty.contains('\n') => {
                    lines.push(format!("{pad}{key_repr}{opt}: {ty} # {comment}"));
                }
                Some(comment) => {
                    lines.push(format!("{pad}# {comment}"));
                    lines.push(format!("{pad}{key_repr}{opt}: {ty}"));
                }
                None => {
                    lines.push(format!("{pad}{key_repr}{opt}: {ty}"));
                }
            }
        }

        if let Some(extra @ Value::Object(_)) = obj.get("additionalProperties") {
            let value_ty = self.render_node(extra, indent, false);
            lines.push(format!("{pad}[str]: {value_ty}"));
        }

        let mut out = lines.join("\n");
        append_object_relations(obj, indent, &mut out);
        out
    }
}

fn is_plain_object_with_props(obj: &Map<String, Value>) -> bool {
    if obj.contains_key("$ref") || obj.contains_key("oneOf") || obj.contains_key("anyOf") {
        return false;
    }
    let is_obj = match obj.get("type") {
        Some(Value::String(s)) => s == "object",
        None => true,
        _ => false,
    };
    is_obj
        && obj
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|p| !p.is_empty())
}

fn union_variants(obj: &Map<String, Value>) -> Option<&[Value]> {
    obj.get("oneOf")
        .or_else(|| obj.get("anyOf"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .map(Vec::as_slice)
}

fn is_null_schema(value: &Value) -> bool {
    value
        .as_object()
        .and_then(|o| o.get("type"))
        .and_then(Value::as_str)
        == Some("null")
}

fn is_complex_schema(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.get("properties")
        .and_then(Value::as_object)
        .is_some_and(|p| !p.is_empty())
        || union_variants(obj).is_some()
}

fn count_local_refs(root: &Value) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    fn walk(value: &Value, counts: &mut HashMap<String, usize>) {
        match value {
            Value::Object(map) => {
                if let Some(r) = map.get("$ref").and_then(Value::as_str)
                    && r.starts_with('#')
                {
                    *counts.entry(r.to_owned()).or_insert(0) += 1;
                }
                for (k, v) in map {
                    // Don't count definitions themselves as uses; only count reachable uses
                    // (plus self-references inside $defs are checked via `references_self`).
                    if k == "$defs" || k == "definitions" {
                        continue;
                    }
                    walk(v, counts);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, counts);
                }
            }
            _ => {}
        }
    }
    walk(root, &mut counts);
    counts
}

fn references_self(target: &Value, self_ref: &str, root: &Value) -> bool {
    let mut seen = HashSet::new();
    fn walk(value: &Value, self_ref: &str, root: &Value, seen: &mut HashSet<String>) -> bool {
        match value {
            Value::Object(map) => {
                if let Some(r) = map.get("$ref").and_then(Value::as_str) {
                    if r == self_ref {
                        return true;
                    }
                    if let Some(ptr) = r.strip_prefix('#')
                        && seen.insert(r.to_owned())
                        && let Some(next) = root.pointer(ptr)
                        && walk(next, self_ref, root, seen)
                    {
                        return true;
                    }
                }
                map.values().any(|v| walk(v, self_ref, root, seen))
            }
            Value::Array(arr) => arr.iter().any(|v| walk(v, self_ref, root, seen)),
            _ => false,
        }
    }
    walk(target, self_ref, root, &mut seen)
}

fn append_default_and_constraints(
    mut base: String,
    obj: &Map<String, Value>,
    primary_type: Option<&str>,
) -> String {
    // String length bounds (e.g., str[1..1024], str[1..], str[<=256]).
    if primary_type == Some("string") {
        let min_len = obj.get("minLength").and_then(Value::as_u64);
        let max_len = obj.get("maxLength").and_then(Value::as_u64);
        if let Some(bounds) = format_string_bounds(min_len, max_len) {
            base.push('[');
            base.push_str(&bounds);
            base.push(']');
        }
    }

    // Default value (e.g., =false, =200, =all).
    let has_default = if let Some(default) = obj.get("default")
        && !default.is_null()
    {
        let lit = format_literal(default);
        if !lit.is_empty() && lit.len() <= 32 {
            base.push('=');
            base.push_str(&lit);
            true
        } else {
            false
        }
    } else {
        false
    };

    // Numeric range bounds (e.g., int>=0, int=200[0..1000], num[0..1]).
    if matches!(primary_type, Some("integer" | "number"))
        && let Some(range) = format_numeric_bounds(obj, has_default)
    {
        base.push_str(&range);
    }

    base
}

fn format_string_bounds(min: Option<u64>, max: Option<u64>) -> Option<String> {
    match (min, max) {
        (Some(lo), Some(hi)) => Some(format!("{lo}..{hi}")),
        (Some(lo), None) if lo > 0 => Some(format!("{lo}..")),
        (None, Some(hi)) => Some(format!("..{hi}")),
        _ => None,
    }
}

fn format_bounds(min: Option<u64>, max: Option<u64>) -> Option<String> {
    match (min, max) {
        (Some(lo), Some(hi)) => Some(format!("{lo}..{hi}")),
        (Some(lo), None) if lo > 0 => Some(format!(">={lo}")),
        (None, Some(hi)) => Some(format!("<={hi}")),
        _ => None,
    }
}

fn format_numeric_bounds(obj: &Map<String, Value>, bracketed: bool) -> Option<String> {
    let min = obj.get("minimum").map(format_number);
    let max = obj.get("maximum").map(format_number);
    let ex_min = obj.get("exclusiveMinimum").map(format_number);
    let ex_max = obj.get("exclusiveMaximum").map(format_number);

    match (min, max, ex_min, ex_max) {
        (Some(lo), Some(hi), _, _) => Some(format!("[{lo}..{hi}]")),
        (Some(lo), None, _, None) => Some(if bracketed {
            format!("[>={lo}]")
        } else {
            format!(">={lo}")
        }),
        (None, Some(hi), None, _) => Some(if bracketed {
            format!("[<={hi}]")
        } else {
            format!("<={hi}")
        }),
        (None, None, Some(lo), Some(hi)) => Some(format!("({lo}..{hi})")),
        (None, None, Some(lo), None) => Some(if bracketed {
            format!("[>{lo}]")
        } else {
            format!(">{lo}")
        }),
        (None, None, None, Some(hi)) => Some(if bracketed {
            format!("[<{hi}]")
        } else {
            format!("<{hi}")
        }),
        _ => None,
    }
}

fn format_number(value: &Value) -> String {
    if let Some(n) = value.as_i64() {
        return n.to_string();
    }
    if let Some(n) = value.as_u64() {
        return n.to_string();
    }
    value.to_string()
}

fn format_literal(value: &Value) -> String {
    match value {
        Value::String(s) if is_simple_unquoted_literal(s) => s.clone(),
        _ => serde_json::to_string(value).unwrap_or_else(|_| "any".to_owned()),
    }
}

fn is_simple_unquoted_literal(s: &str) -> bool {
    !s.is_empty()
        && !matches!(s, "true" | "false" | "null")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

fn format_key(key: &str) -> String {
    let mut chars = key.chars();
    let valid_ident = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if valid_ident {
        key.to_owned()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| format!("\"{key}\""))
    }
}

fn sanitize_type_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    if cleaned.is_empty() {
        "Ref".to_owned()
    } else {
        cleaned
    }
}

fn schema_order(schema: &Value) -> (u8, &str) {
    match schema
        .as_object()
        .and_then(|o| o.get("x-agena-order"))
        .and_then(Value::as_str)
    {
        Some(order) => (0, order),
        None => (1, ""),
    }
}

fn short_doc_comment(schema: &Value) -> Option<String> {
    let raw = schema.get("description").and_then(Value::as_str)?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let truncated: String = chars.by_ref().take(MAX_DOC_COMMENT_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

fn append_object_relations(obj: &Map<String, Value>, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    if let Some(deps) = obj.get("dependentRequired").and_then(Value::as_object) {
        let mut entries: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (k, v) in deps {
            if let Some(arr) = v.as_array() {
                let reqs: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                if !reqs.is_empty() {
                    entries.insert(k.as_str(), reqs);
                }
            }
        }
        if !entries.is_empty() {
            let formatted: Vec<String> = entries
                .into_iter()
                .map(|(k, reqs)| format!("{k} -> {}", reqs.join(", ")))
                .collect();
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("{pad}# requires: {}", formatted.join("; ")));
        }
    }
    if let Some(min_props) = obj.get("minProperties").and_then(Value::as_u64)
        && min_props > 0
    {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{pad}# min_properties: {min_props}"));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::render_compact_idl;

    #[test]
    fn renders_flat_schema_with_inline_bounds_defaults_and_strips_noise() {
        let schema = json!({
            "$defs": {
                "GlobKind": {
                    "type": "string",
                    "enum": ["all", "file", "directory"]
                }
            },
            "type": "object",
            "required": ["pattern"],
            "additionalProperties": false,
            "properties": {
                "pattern": {
                    "type": "string",
                    "minLength": 1,
                    "x-agena-order": "000000",
                    "x-agena-non-empty": true,
                    "not": {"type": "string", "pattern": "^[\\u0009-\\u000D\\u0020]*$"},
                    "description": "Glob pattern to match."
                },
                "limit": {
                    "type": ["integer", "null"],
                    "format": "uint32",
                    "minimum": 0,
                    "maximum": 1000,
                    "default": 200,
                    "x-agena-order": "000001",
                    "description": "Max paths."
                },
                "kind": {
                    "$ref": "#/$defs/GlobKind",
                    "default": "all",
                    "x-agena-order": "000002"
                },
                "exclude": {
                    "type": "array",
                    "items": {"type": "string"},
                    "maxItems": 32,
                    "x-agena-order": "000003"
                }
            }
        });

        let rendered = render_compact_idl(&schema);
        assert!(rendered.contains("pattern: str[1..] # Glob pattern to match."), "{rendered}");
        assert!(rendered.contains("limit?: int=200[0..1000] # Max paths."), "{rendered}");
        assert!(rendered.contains("kind?: all|file|directory=all"), "{rendered}");
        assert!(rendered.contains("exclude?: str[<=32]"), "{rendered}");
        assert!(!rendered.contains("x-agena"), "{rendered}");
        assert!(!rendered.contains("\\u0009"), "{rendered}");
        assert!(!rendered.contains("|null"), "{rendered}");
    }

    #[test]
    fn hoists_recursive_ref_and_formats_maps() {
        let schema = json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "description": "Target file path." },
                "headers": { "type": "object", "additionalProperties": { "type": "string" } },
                "tree": { "$ref": "#/$defs/Node" }
            },
            "$defs": {
                "Node": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" },
                        "next": { "$ref": "#/$defs/Node" }
                    }
                }
            }
        });

        let rendered = render_compact_idl(&schema);
        assert!(rendered.contains("type Node = {"), "{rendered}");
        assert!(rendered.contains("next?: Node"), "{rendered}");
        assert!(rendered.contains("headers?: map<str, str>"), "{rendered}");
        let path_pos = rendered.find("path: str # Target file path.").unwrap();
        let headers_pos = rendered.find("headers?: map<str, str>").unwrap();
        assert!(path_pos < headers_pos, "{rendered}");
    }
}
