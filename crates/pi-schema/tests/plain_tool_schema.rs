use pi_schema::{ValidationError, parse};
use serde_json::{Value, json};

fn error(path: &str, keyword: &'static str, message: &str) -> ValidationError {
    ValidationError { path: path.into(), keyword, message: message.into() }
}

fn accepts(schema: &Value, input: Value) {
    assert_eq!(parse(schema, &input), Ok(input));
}

#[test]
fn unevaluated_properties_uses_all_successful_union_branches_only() {
    let schema = json!({
        "anyOf": [
            {"properties": {"a": true}},
            {"patternProperties": {"^b": true}},
            {"properties": {"x/~": true}, "required": ["missing"]}
        ],
        "unevaluatedProperties": false
    });
    accepts(&schema, json!({"a": 1, "b": 2}));
    assert_eq!(
        parse(&schema, &json!({"a": 1, "b": 2, "x/~": 3})),
        Err(vec![error("/x~1~0", "unevaluatedProperties", "unknown field")])
    );

    let schema = json!({
        "oneOf": [
            {"properties":{"a": true}, "required": ["a"]},
            {"properties":{"b": true}, "required": ["b"]}
        ],
        "unevaluatedProperties": false
    });
    accepts(&schema, json!({"a": 1}));
    assert_eq!(
        parse(&schema, &json!({"a": 1, "b": 2})),
        Err(vec![error("", "oneOf", "matches more than one alternative")])
    );
}

#[test]
fn same_instance_applicators_propagate_without_leaking_into_nested_rules() {
    let schema = json!({
        "$defs": {"base":{"$anchor":"base", "properties":{"declared": true}}},
        "$ref": "#base",
        "allOf": [{"properties": {"intersection": true}}],
        "if": {"properties": {"tag":{"const": true}}, "required":["tag"]},
        "then": {"properties": {"yes":true}},
        "else": {"properties": {"no":true}},
        "dependentSchemas": {"declared": {"properties": {"dependent": true}}},
        "unevaluatedProperties": false
    });
    accepts(&schema, json!({"tag":true,"yes":1,"declared":1,"dependent":2,"intersection":3}));
    accepts(&schema, json!({"no":1}));
    assert_eq!(
        parse(&schema, &json!({"tag":false,"no":1,"dependent":2})),
        Err(vec![
            error("/tag", "unevaluatedProperties", "unknown field"),
            error("/dependent", "unevaluatedProperties", "unknown field"),
        ])
    );
    let isolated = json!({"properties":{"a":true}, "allOf":[{"unevaluatedProperties":false}]});
    assert_eq!(parse(&isolated, &json!({"a":1})), Err(vec![error("/a", "unevaluatedProperties", "unknown field")]));
    let additional = json!({"allOf":[{"additionalProperties":true}], "unevaluatedProperties":false});
    accepts(&additional, json!({"a":1}));
    let condition = json!({"if":{"properties":{"a":true}}, "unevaluatedProperties":false});
    accepts(&condition, json!({"a":1}));
}

#[test]
fn unevaluated_items_handles_sparse_contains_prefixes_and_schema_rules() {
    let schema = json!({
        "allOf": [{"prefixItems":[true]}, {"contains":{"type":"string"}}],
        "unevaluatedItems": false
    });
    accepts(&schema, json!([0, "a", "b"]));
    assert_eq!(
        parse(&schema, &json!([0, 1, "a", 2])),
        Err(vec![
            error("/1", "unevaluatedItems", "unexpected item"),
            error("/3", "unevaluatedItems", "unexpected item")
        ])
    );
    let schema = json!({
        "anyOf":[{"contains":{"type":"integer"}, "maxContains":1}, {"contains":{"type":"string"}}],
        "unevaluatedItems":{"type":"boolean"}
    });
    accepts(&schema, json!([1, "a", true]));
    assert_eq!(
        parse(&schema, &json!([1, 2, "a", true])),
        Err(vec![
            error("/0", "type", "expected boolean, got integer"),
            error("/1", "type", "expected boolean, got integer")
        ])
    );
    let legacy = json!({"allOf":[{"items":[true],"additionalItems":true}],"unevaluatedItems":false});
    accepts(&legacy, json!([1, 2]));
}

#[test]
fn references_resolve_from_embedded_resources_and_coerce_static_targets() {
    let schema = json!({
        "$id":"https://schemas.example/tool.json",
        "$defs":{
            "input":{
                "$id":"nested/input.json",
                "$defs":{"local":{"$anchor":"count","type":"integer"}},
                "properties":{
                    "local":{"$ref":"#count"},
                    "sibling":{"$ref":"../shared/count.json#n"},
                    "pointer":{"$ref":"#/%24defs/local"}
                },
                "required":["local","sibling","pointer"]
            },
            "shared":{"$id":"shared/count.json","$anchor":"n","type":"integer"}
        },
        "$ref":"nested/input.json"
    });
    assert_eq!(
        parse(&schema, &json!({"local":"1","sibling":"2","pointer":"3"})),
        Ok(json!({"local":1,"sibling":2,"pointer":3}))
    );
    assert_eq!(
        parse(&schema, &json!({"local":1,"sibling":"no","pointer":3})),
        Err(vec![error("/sibling", "type", "expected integer, got string")])
    );
    let no_fake_id = json!({"$ref":"fake", "default":{"$id":"fake"}});
    assert_eq!(parse(&no_fake_id, &json!(1)), Err(vec![error("", "$ref", "unresolved reference fake")]));
    let pointer = json!({"$defs":{"":{"type":"integer"}}, "$ref":"#%2F%24defs%2F"});
    assert_eq!(parse(&pointer, &json!("3")), Ok(json!(3)));
}

#[test]
fn dynamic_reference_selects_the_outermost_resource_anchor_only_when_bookended() {
    let schema = json!({
        "$id":"https://schemas.example/strict",
        "$dynamicAnchor":"node",
        "$ref":"tree",
        "unevaluatedProperties":false,
        "$defs":{"tree":{
            "$id":"tree",
            "$dynamicAnchor":"node",
            "properties":{"children":{"type":"array", "items":{"$dynamicRef":"#node"}}}
        }}
    });
    accepts(&schema, json!({"children":[{"children":[{}]}]}));
    assert!(parse(&schema, &json!({"children":[{"extra":1}]})).is_err());

    let fallback = json!({
        "$defs":{"target":{"$anchor":"number","type":"number"}},
        "$dynamicRef":"#number"
    });
    accepts(&fallback, json!(3));
    assert_eq!(
        parse(&fallback, &json!("x")),
        Err(vec![error("", "$dynamicRef", "does not match the dynamically referenced schema")])
    );
}

#[test]
fn tool_patterns_reject_at_schema_time_but_typebox_check_is_unchanged() {
    let schema = json!({"anyOf":[true,{"properties":{"absent":{"pattern":"["}}}]});
    assert_eq!(
        parse(&schema, &json!({})),
        Err(vec![error("", "pattern", "invalid or unsupported regex pattern \"[\"")])
    );
    let referenced = json!({
        "$defs":{"target":{"$anchor":"target","patternProperties":{"[":true}}},
        "$ref":"#target"
    });
    assert_eq!(
        parse(&referenced, &json!({})),
        Err(vec![error("", "patternProperties", "invalid or unsupported regex pattern \"[\"")])
    );
    accepts(&json!({"$defs":{"unused":{"pattern":"["}}}), json!(null));
    assert!(pi_schema::check(&schema, &json!({})));
}
