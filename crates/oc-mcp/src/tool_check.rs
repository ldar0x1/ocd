//! Per-tool checks of a `tools/list` result (opencode 2.2.7 `core/src/mcp/client.ts` `tools()`).
//!
//! Upstream's SDK patch leaves the listed tools unchecked (`tools: z.array(z.unknown())`), so one malformed tool
//! doesn't fail the whole list. Each tool is checked on its own and copied, keeping the server's fields except
//! `icons`, each only when it has the right type. A tool that is not an object, has no usable name or no object
//! input schema is skipped with the warning "skipping invalid MCP tool".

use std::cmp::Ordering;

use serde_json::{Map, Value};

fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// Checks and copies one listed tool; `Err(reason)` skips it.
pub fn check_tool(tool: &Value) -> Result<Map<String, Value>, &'static str> {
    let Some(tool) = tool.as_object() else { return Err("not an object") };
    let name = match tool.get("name") {
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        _ => return Err("name is not a non-empty string"),
    };
    let Some(input) = record(tool.get("inputSchema")) else { return Err("inputSchema is not an object") };
    if input.get("type").is_some_and(|t| t.as_str() != Some("object")) {
        return Err("inputSchema type is not \"object\"");
    }
    // Match the saved listing's key order (`type`, `properties`, `required`, then the rest) so switching to live
    // tools preserves the prompt prefix (2.6.4 #69692). Providers reject malformed top-level fields.
    Ok(out_tool(tool, name, ordered_schema(&canonical_map(input, false))))
}

/// The keys under which a schema holds literal values, whose arrays keep their order.
const LITERAL_KEYS: [&str; 5] = ["const", "default", "example", "examples", "enum"];

/// `canonicalize` (2.7.0 #75516): JSON object members and a schema's `required` arrays are unordered, so a server that
/// lists them in another order sends the same tools. Literal values and other arrays keep their order.
fn canonicalize(value: &Value, literal: bool) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(|item| canonicalize(item, literal)).collect()),
        Value::Object(map) => Value::Object(canonical_map(map, literal)),
        other => other.clone(),
    }
}

fn canonical_map(map: &Map<String, Value>, literal: bool) -> Map<String, Value> {
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|(a, _), (b, _)| js_key_cmp(a, b));
    entries
        .into_iter()
        .map(|(key, value)| {
            let strings = value.as_array().filter(|items| !literal && key == "required" && items.iter().all(Value::is_string));
            let value = match strings {
                Some(items) => {
                    let mut items = items.clone();
                    items.sort_by(|a, b| utf16_cmp(a.as_str().unwrap_or_default(), b.as_str().unwrap_or_default()));
                    Value::Array(items)
                }
                None => canonicalize(value, literal || LITERAL_KEYS.contains(&key.as_str())),
            };
            (key.clone(), value)
        })
        .collect()
}

fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Sorted keys as the JS object built from them enumerates them: array indexes ascending, then the rest.
fn js_key_cmp(a: &str, b: &str) -> Ordering {
    let index = |key: &str| key.parse::<u32>().ok().filter(|n| *n != u32::MAX && n.to_string() == key);
    match (index(a), index(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => utf16_cmp(a, b),
    }
}

/// `{type: "object", properties?, required?, ...rest}`: the input schema in the saved order, with `properties` only
/// when it is an object and `required` only when it lists strings.
pub fn ordered_schema(input: &Map<String, Value>) -> Map<String, Value> {
    let mut schema = Map::new();
    schema.insert("type".into(), Value::String("object".into()));
    if let Some(properties) = record(input.get("properties")) {
        schema.insert("properties".into(), Value::Object(properties.clone()));
    }
    if let Some(Value::Array(required)) = input.get("required")
        && required.iter().all(Value::is_string)
    {
        schema.insert("required".into(), Value::Array(required.clone()));
    }
    for (key, value) in input {
        if !matches!(key.as_str(), "type" | "properties" | "required") {
            schema.insert(key.clone(), value.clone());
        }
    }
    schema
}

fn out_tool(tool: &Map<String, Value>, name: String, schema: Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("name".into(), Value::String(name));
    for key in ["title", "description"] {
        if let Some(value @ Value::String(_)) = tool.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    out.insert("inputSchema".into(), Value::Object(schema));
    for key in ["outputSchema", "annotations", "execution", "_meta"] {
        if let Some(value @ Value::Object(_)) = tool.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    out
}

/// MCP Apps (`withoutView`, 2.7.0 #72689): a view is one of its server's resources, so a server that offers none can't
/// show one, as when a gateway passes a server's tools through without its resources. Its tools answer as plain tools;
/// who may call them stays.
pub fn without_view(tool: &mut Map<String, Value>) {
    let Some(Value::Object(meta)) = tool.get_mut("_meta") else { return };
    meta.shift_remove("ui/resourceUri");
    if let Some(Value::Object(ui)) = meta.get_mut("ui") {
        ui.shift_remove("resourceUri");
    }
}

/// Checks every listed tool, logging each skipped one (`{server, tool, reason}`) after the list is built.
pub fn check_tools(server: &str, tools: Vec<Value>) -> Vec<Map<String, Value>> {
    let mut skipped = Vec::new();
    let checked = tools
        .into_iter()
        .filter_map(|tool| match check_tool(&tool) {
            Ok(checked) => Some(checked),
            Err(reason) => {
                skipped.push((tool.as_object().and_then(|t| t.get("name")).cloned(), reason));
                None
            }
        })
        .collect();
    for (tool, reason) in skipped {
        let tool = tool.map(|t| t.to_string()).unwrap_or_else(|| "undefined".into());
        tracing::warn!(server = %server, tool = %tool, reason = %reason, "skipping invalid MCP tool");
    }
    checked
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skips_tools_that_cannot_be_called() {
        assert_eq!(check_tool(&json!("x")), Err("not an object"));
        assert_eq!(check_tool(&json!({"name": "", "inputSchema": {}})), Err("name is not a non-empty string"));
        assert_eq!(check_tool(&json!({"name": 3, "inputSchema": {}})), Err("name is not a non-empty string"));
        assert_eq!(check_tool(&json!({"name": "a"})), Err("inputSchema is not an object"));
        assert_eq!(check_tool(&json!({"name": "a", "inputSchema": []})), Err("inputSchema is not an object"));
        assert_eq!(check_tool(&json!({"name": "a", "inputSchema": {"type": "string"}})), Err("inputSchema type is not \"object\""));
        assert_eq!(check_tool(&json!({"name": "a", "inputSchema": {"type": null}})), Err("inputSchema type is not \"object\""));
    }

    #[test]
    fn copies_fields_of_the_right_type() {
        let tool = check_tool(&json!({
            "name": "t",
            "title": 5,
            "description": "d",
            "icons": [{"src": "x"}],
            "inputSchema": {"required": ["a", 1], "properties": [], "$schema": "s", "additionalProperties": false},
            "outputSchema": {"type": "string"},
            "annotations": {"readOnlyHint": "yes"},
            "execution": true,
            "_meta": {"k": 1},
        }))
        .unwrap();
        assert_eq!(
            Value::Object(tool.clone()),
            json!({
                "name": "t",
                "description": "d",
                "inputSchema": {"$schema": "s", "additionalProperties": false, "type": "object"},
                "outputSchema": {"type": "string"},
                "annotations": {"readOnlyHint": "yes"},
                "_meta": {"k": 1},
            })
        );
        let keys: Vec<&String> = tool["inputSchema"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["type", "$schema", "additionalProperties"]);
        // `type`, `properties` and `required` come first, as the saved listing has them (2.6.4 #69692).
        let tool = check_tool(&json!({"name": "t", "inputSchema": {"required": ["q"], "type": "object", "properties": {"q": {}}, "x": 1}})).unwrap();
        let keys: Vec<&String> = tool["inputSchema"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["type", "properties", "required", "x"]);
        // As Python (pydantic) servers send them: `properties`, an extra top-level `title`, then `type`.
        let tool = check_tool(&json!({"name": "echo", "inputSchema": {"properties": {}, "title": "echoArguments", "type": "object"}})).unwrap();
        assert_eq!(serde_json::to_string(&tool["inputSchema"]).unwrap(), r#"{"type":"object","properties":{},"title":"echoArguments"}"#);
    }

    /// 2.7.0 #75516: the same schema listed in another order is the same tool, byte for byte.
    #[test]
    fn sorts_schema_keys_and_required_but_not_literal_arrays() {
        let tool = check_tool(&json!({
            "name": "t",
            "inputSchema": {
                "$schema": "s",
                "required": ["b", "a"],
                "additionalProperties": false,
                "properties": {
                    "b": {"type": "object", "required": ["z", "y"], "properties": {"z": {}, "y": {}, "10": {}, "9": {}}},
                    "a": {
                        "type": "string",
                        "enum": ["two", "one"],
                        "default": {"required": ["b", "a"], "a": 1},
                        "description": "d",
                        "anyOf": [{"type": "string"}, {"const": ["y", "x"]}],
                    },
                    "required": {"type": "array", "items": {"type": "number", "minimum": 0}},
                },
                "type": "object",
            },
            "outputSchema": {"type": "object", "properties": {"b": {}, "a": {}}},
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_string(&tool["inputSchema"]).unwrap(),
            concat!(
                r#"{"type":"object","properties":{"#,
                r#""a":{"anyOf":[{"type":"string"},{"const":["y","x"]}],"default":{"a":1,"required":["b","a"]},"description":"d","enum":["two","one"],"type":"string"},"#,
                r#""b":{"properties":{"9":{},"10":{},"y":{},"z":{}},"required":["y","z"],"type":"object"},"#,
                r#""required":{"items":{"minimum":0,"type":"number"},"type":"array"}},"#,
                r#""required":["a","b"],"$schema":"s","additionalProperties":false}"#
            )
        );
        // The output schema is kept as sent.
        assert_eq!(serde_json::to_string(&tool["outputSchema"]).unwrap(), r#"{"type":"object","properties":{"b":{},"a":{}}}"#);
    }

    #[test]
    fn a_tool_without_a_view_keeps_who_may_call_it() {
        let mut tool = check_tool(&json!({
            "name": "t",
            "inputSchema": {},
            "_meta": {"ui/resourceUri": "ui://x", "a": 1, "ui": {"resourceUri": "ui://x", "visibility": ["app"]}, "b": 2},
        }))
        .unwrap();
        without_view(&mut tool);
        assert_eq!(serde_json::to_string(&tool["_meta"]).unwrap(), r#"{"a":1,"ui":{"visibility":["app"]},"b":2}"#);
        let mut odd = check_tool(&json!({"name": "t", "inputSchema": {}, "_meta": {"ui": "x"}})).unwrap();
        without_view(&mut odd);
        assert_eq!(odd["_meta"], json!({"ui": "x"}));
    }

    #[test]
    fn keeps_valid_tools_and_drops_malformed_ones() {
        let tools = check_tools(
            "s",
            vec![
                json!({"name": "good_one", "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}}}),
                json!({"name": "bad_schema", "inputSchema": {"type": "string"}}),
                json!({"name": "bad_annotations", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": "yes"}}),
                json!({"name": "good_two", "inputSchema": {}}),
            ],
        );
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["good_one", "bad_annotations", "good_two"]);
        assert_eq!(tools[2]["inputSchema"], json!({"type": "object"}));
    }
}
