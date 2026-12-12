//! JSON Schema checks with TypeBox's keyword order and error messages (`en_US` locale).

use std::collections::HashSet;
use std::sync::Arc;

use regex::Regex;
use serde_json::{Map, Value};

use super::formats::test_format;
use super::resolver::{Resolver, address};

/// TypeBox stops collecting errors at this many per context.
const MAX_ERRORS: usize = 8;

/// One failed keyword: where, and the message TypeBox prints for it.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaError {
    pub keyword: &'static str,
    pub instance_path: String,
    pub message: String,
    /// For `required`: the missing properties.
    pub required: Vec<String>,
}

/// A numeric bound keyword, its comparison as TypeBox prints it, and the passing test.
pub(crate) type BoundCheck = (&'static str, &'static str, fn(f64, f64) -> bool);

pub struct Checker<'a> {
    root: &'a Value,
    pub errors: Vec<SchemaError>,
    /// The `$ref` targets being checked, each with the value it is checked on, as addresses.
    following: Vec<(usize, usize)>,
    /// A `$ref` that names nothing fails instead of passing (pi-schema's `unresolvedRefs: "reject"`).
    reject_unresolved: bool,
    /// Stop at the first error: only whether the value passes counts.
    first_error_only: bool,
    resolver: Option<Arc<Resolver<'a>>>,
    scope: Vec<usize>,
}

/// Indexes into the current instance's array or object iteration order.
#[derive(Default)]
pub(crate) struct Evaluated {
    indexes: Option<HashSet<usize>>,
    all: bool,
}

impl Evaluated {
    fn tracking() -> Self {
        Self { indexes: Some(HashSet::new()), all: false }
    }

    pub(crate) fn has(&self, index: usize) -> bool {
        self.all || self.indexes.as_ref().is_some_and(|indexes| indexes.contains(&index))
    }

    fn mark(&mut self, index: usize) {
        if let Some(indexes) = &mut self.indexes {
            indexes.insert(index);
        }
    }

    fn merge(&mut self, other: Self) {
        if let Some(indexes) = &mut self.indexes {
            self.all |= other.all;
            indexes.extend(other.indexes.into_iter().flatten());
        }
    }

    fn fresh(&self) -> Self {
        if self.indexes.is_some() { Self::tracking() } else { Self::default() }
    }
}

#[derive(Clone, Copy)]
enum Evaluation {
    Full,
    BeforeUnevaluated,
}

#[derive(Clone, Copy)]
pub(crate) enum Reference {
    Static,
    Dynamic,
}

/// Numbers as JavaScript prints them: integers without a fraction.
pub fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 { format!("{}", value as i64) } else { value.to_string() }
}

/// Exact decimal fallback for a quotient that rounded away from an integer.
pub(crate) fn is_multiple(value: f64, divisor: f64) -> bool {
    let quotient = value / divisor;
    if quotient.fract() == 0.0 {
        return true;
    }
    if !quotient.is_finite() {
        return value % divisor == 0.0;
    }
    fn decimal(value: f64) -> Option<(u128, i32)> {
        let text = format!("{:e}", value.abs());
        let (mantissa, exponent) = text.split_once('e')?;
        let fraction = mantissa.split_once('.').map_or(0, |(_, digits)| digits.len() as i32);
        let coefficient = mantissa.replace('.', "").parse().ok()?;
        Some((coefficient, exponent.parse::<i32>().ok()? - fraction))
    }
    let Some(((value, value_scale), (divisor, divisor_scale))) = decimal(value).zip(decimal(divisor)) else {
        return false;
    };
    if value_scale >= divisor_scale {
        let mut remainder = value % divisor;
        for _ in divisor_scale..value_scale {
            remainder = (remainder * 10) % divisor;
        }
        remainder == 0
    } else {
        10_u128
            .checked_pow((divisor_scale - value_scale) as u32)
            .and_then(|scale| divisor.checked_mul(scale))
            .is_some_and(|divisor| value % divisor == 0)
    }
}

fn schema_types(schema: &Map<String, Value>) -> Option<Vec<&str>> {
    match schema.get("type")? {
        Value::String(kind) => Some(vec![kind.as_str()]),
        Value::Array(kinds) => Some(kinds.iter().filter_map(Value::as_str).collect()),
        _ => None,
    }
}

pub fn matches_type(value: &Value, kind: &str) -> bool {
    match kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|number| number.fract() == 0.0),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => false,
    }
}

/// Deep equality where `1` equals `1.0`, as in JavaScript.
pub fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| json_equal(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(key, value)| b.get(key).is_some_and(|other| json_equal(value, other)))
        }
        _ => left == right,
    }
}

/// The subschema of `schema` whose `$id` is `id`.
fn find_id<'a>(schema: &'a Value, id: &str) -> Option<&'a Value> {
    match schema {
        Value::Object(object) if object.get("$id").and_then(Value::as_str) == Some(id) => Some(schema),
        Value::Object(object) => object.values().find_map(|child| find_id(child, id)),
        Value::Array(items) => items.iter().find_map(|child| find_id(child, id)),
        _ => None,
    }
}

/// A URI fragment with `%XX` escapes decoded.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%').then(|| text.get(index + 1..index + 3)).flatten();
        match escaped.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn regex(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

impl<'a> Checker<'a> {
    pub fn new(root: &'a Value) -> Self {
        Self {
            root,
            errors: Vec::new(),
            following: Vec::new(),
            reject_unresolved: false,
            first_error_only: false,
            resolver: None,
            scope: Vec::new(),
        }
    }

    /// A checker on which a `$ref` that names nothing rejects the values at its place.
    pub fn rejecting_unresolved_refs(mut self) -> Self {
        self.reject_unresolved = true;
        self.resolver = Some(Arc::new(Resolver::new(self.root)));
        self
    }

    /// A checker without errors that knows the `$ref` targets this one is in.
    pub(crate) fn nested(&self) -> Self {
        Self {
            errors: Vec::new(),
            following: self.following.clone(),
            resolver: self.resolver.clone(),
            scope: self.scope.clone(),
            ..*self
        }
    }

    /// Whether `value` matches `schema`, without keeping errors.
    pub fn is_valid(&self, value: &Value, schema: &Value) -> bool {
        Self { first_error_only: true, ..self.nested() }.check(value, schema, "")
    }

    fn add(&mut self, keyword: &'static str, path: &str, message: String) -> bool {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(SchemaError { keyword, instance_path: path.into(), message, required: Vec::new() });
        }
        false
    }

    /// Resolve a local `$ref` (`#`, `#/$defs/x`, `#/definitions/x`) against the root schema, or a
    /// subschema whose `$id` is the reference.
    pub(crate) fn resolve(&self, node: &Value, reference: &str, kind: Reference) -> Option<&'a Value> {
        if let Some(resolver) = &self.resolver {
            let scope = match kind {
                Reference::Static => &[][..],
                Reference::Dynamic => &self.scope,
            };
            return resolver.resolve(node, reference, scope);
        }
        let Some(pointer) = reference.strip_prefix('#') else { return find_id(self.root, reference) };
        if pointer.is_empty() {
            return Some(self.root);
        }
        let mut current = self.root;
        for token in pointer.trim_start_matches('/').split('/') {
            let token = percent_decode(token).replace("~1", "/").replace("~0", "~");
            current = match current {
                Value::Object(object) => object.get(&token)?,
                Value::Array(items) => items.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    /// Check `value` against `schema`, collecting errors; every keyword runs, like TypeBox.
    pub fn check(&mut self, value: &Value, schema: &Value, path: &str) -> bool {
        self.evaluate(value, schema, path, &mut Evaluated::default(), Evaluation::Full)
    }

    pub(crate) fn evaluated(&self, value: &Value, schema: &Value) -> Option<Evaluated> {
        let mut annotations = Evaluated::tracking();
        self.nested()
            .evaluate(value, schema, "", &mut annotations, Evaluation::BeforeUnevaluated)
            .then_some(annotations)
    }

    fn evaluate(
        &mut self,
        value: &Value,
        node: &Value,
        path: &str,
        output: &mut Evaluated,
        evaluation: Evaluation,
    ) -> bool {
        if self.errors.len() >= MAX_ERRORS || (self.first_error_only && !self.errors.is_empty()) {
            return false;
        }
        let schema = match node {
            Value::Bool(true) => return true,
            Value::Bool(false) => return self.add("boolean", path, "schema is false".into()),
            Value::Object(schema) => schema,
            _ => return true,
        };
        let scoped = self.resolver.as_ref().is_some_and(|resolver| resolver.is_resource(node));
        if scoped {
            self.scope.push(address(node));
        }
        let mut evaluated = if self.resolver.is_some()
            && (schema.contains_key("unevaluatedProperties") || schema.contains_key("unevaluatedItems"))
        {
            Evaluated::tracking()
        } else {
            output.fresh()
        };
        let mut ok = true;
        if let Some(kinds) = schema_types(schema)
            && !kinds.iter().any(|kind| matches_type(value, kind))
        {
            let message = match schema.get("type") {
                Some(Value::String(kind)) => format!("must be {kind}"),
                _ => format!("must be either {}", kinds.join(" or ")),
            };
            ok &= self.add("type", path, message);
        }
        match value {
            Value::Object(object) => ok &= self.check_object(value, object, schema, path, &mut evaluated),
            Value::Array(items) => ok &= self.check_array(items, schema, path, &mut evaluated),
            Value::String(text) => ok &= self.check_string(text, schema, path),
            Value::Number(number) => ok &= self.check_number(number.as_f64().unwrap_or_default(), schema, path),
            _ => {}
        }
        for (keyword, kind) in [("$ref", Reference::Static), ("$dynamicRef", Reference::Dynamic)] {
            if matches!(kind, Reference::Dynamic) && self.resolver.is_none() {
                continue;
            }
            let Some(target) = schema.get(keyword).and_then(Value::as_str) else { continue };
            match self.resolve(node, target, kind) {
                Some(resolved) => {
                    // The same schema on the same value again is a `$ref` cycle. It adds no constraint, and
                    // following it would not end: schemas come from tools and servers.
                    let step = (std::ptr::from_ref(resolved).addr(), std::ptr::from_ref(value).addr());
                    if !self.following.contains(&step) {
                        self.following.push(step);
                        let entered = self.resolver.as_ref().is_some_and(|resolver| {
                            resolver.base(node) != resolver.base(resolved) && resolved.is_object()
                        });
                        if entered {
                            self.scope.push(address(resolved));
                        }
                        ok &= self.evaluate(value, resolved, path, &mut evaluated, Evaluation::Full);
                        if entered {
                            self.scope.pop();
                        }
                        self.following.pop();
                    }
                }
                None if self.reject_unresolved => {
                    ok &= self.add(keyword, path, format!("unresolved reference {target}"));
                }
                None => {}
            }
        }
        if let Some(expected) = schema.get("const")
            && !json_equal(expected, value)
        {
            ok &= self.add("const", path, "must be equal to constant".into());
        }
        if let Some(Value::Array(options)) = schema.get("enum")
            && !options.iter().any(|option| json_equal(option, value))
        {
            ok &= self.add("enum", path, "must be equal to one of the allowed values".into());
        }
        if let Some(condition) = schema.get("if") {
            ok &= self.check_if(value, condition, schema, path, &mut evaluated);
        }
        if let Some(negated) = schema.get("not")
            && self.is_valid(value, negated)
        {
            ok &= self.add("not", path, "must not be valid".into());
        }
        if let Some(Value::Array(schemas)) = schema.get("allOf") {
            for schema in schemas {
                let mut branch = evaluated.fresh();
                if let Some(errors) = self.errors_of(value, schema, path, &mut branch) {
                    ok = false;
                    self.merge(errors);
                } else {
                    evaluated.merge(branch);
                }
            }
        }
        if let Some(Value::Array(schemas)) = schema.get("anyOf") {
            ok &= self.check_union(value, schemas, path, &mut evaluated, "anyOf");
        }
        if let Some(Value::Array(schemas)) = schema.get("oneOf") {
            ok &= self.check_union(value, schemas, path, &mut evaluated, "oneOf");
        }
        if ok && matches!(evaluation, Evaluation::Full) && self.resolver.is_some() {
            ok &= self.check_unevaluated(value, schema, path, &mut evaluated);
        }
        if ok {
            output.merge(evaluated);
        }
        if scoped {
            self.scope.pop();
        }
        ok
    }

    /// Errors of `schema` alone, in a fresh context (TypeBox runs logical operands this way).
    fn errors_of(
        &self,
        value: &Value,
        schema: &Value,
        path: &str,
        evaluated: &mut Evaluated,
    ) -> Option<Vec<SchemaError>> {
        let mut nested = self.nested();
        (!nested.evaluate(value, schema, path, evaluated, Evaluation::Full)).then_some(nested.errors)
    }

    fn merge(&mut self, errors: Vec<SchemaError>) {
        for error in errors {
            if self.errors.len() < MAX_ERRORS {
                self.errors.push(error);
            }
        }
    }

    fn check_if(
        &mut self,
        value: &Value,
        condition: &Value,
        schema: &Map<String, Value>,
        path: &str,
        evaluated: &mut Evaluated,
    ) -> bool {
        let (branch, name) = if self.nested().evaluate(value, condition, "", evaluated, Evaluation::Full) {
            (schema.get("then"), "then")
        } else {
            (schema.get("else"), "else")
        };
        branch.is_none_or(|branch| {
            self.nested().evaluate(value, branch, "", evaluated, Evaluation::Full)
                || self.add("if", path, format!("must match \"{name}\" schema"))
        })
    }

    fn check_union(
        &mut self,
        value: &Value,
        schemas: &[Value],
        path: &str,
        evaluated: &mut Evaluated,
        keyword: &'static str,
    ) -> bool {
        let mut failed = Vec::new();
        let mut passing = 0;
        for schema in schemas {
            let mut branch = evaluated.fresh();
            if let Some(errors) = self.errors_of(value, schema, path, &mut branch) {
                failed.push(errors);
            } else {
                passing += 1;
                evaluated.merge(branch);
            }
        }
        if passing == 1 || (passing > 0 && keyword == "anyOf") {
            return true;
        }
        if passing == 0 {
            failed.into_iter().for_each(|errors| self.merge(errors));
        }
        let message =
            if keyword == "anyOf" { "must match a schema in anyOf" } else { "must match exactly one schema in oneOf" };
        self.add(keyword, path, message.into())
    }

    fn check_unevaluated(
        &mut self,
        value: &Value,
        schema: &Map<String, Value>,
        path: &str,
        evaluated: &mut Evaluated,
    ) -> bool {
        let mut ok = true;
        if let (Some(rule), Some(object)) = (schema.get("unevaluatedProperties"), value.as_object()) {
            for (index, (key, item)) in object.iter().enumerate() {
                if !evaluated.has(index) {
                    ok &= self.check(item, rule, &format!("{path}/{key}"));
                }
            }
            evaluated.all = true;
        }
        if let (Some(rule), Some(items)) = (schema.get("unevaluatedItems"), value.as_array()) {
            for (index, item) in items.iter().enumerate() {
                if !evaluated.has(index) {
                    ok &= self.check(item, rule, &format!("{path}/{index}"));
                }
            }
            evaluated.all = true;
        }
        ok
    }

    fn property_patterns(schema: &Map<String, Value>) -> Vec<(Regex, &Value)> {
        let Some(Value::Object(patterns)) = schema.get("patternProperties") else { return Vec::new() };
        patterns.iter().filter_map(|(pattern, schema)| Some((regex(pattern)?, schema))).collect()
    }

    fn check_object(
        &mut self,
        value: &Value,
        object: &Map<String, Value>,
        schema: &Map<String, Value>,
        path: &str,
        evaluated: &mut Evaluated,
    ) -> bool {
        let mut ok = true;
        if let Some(Value::Array(required)) = schema.get("required") {
            let missing: Vec<String> = required
                .iter()
                .filter_map(Value::as_str)
                .filter(|key| !object.contains_key(*key))
                .map(String::from)
                .collect();
            if !missing.is_empty() {
                let message = format!("must have required properties {}", missing.join(", "));
                ok &= self.add("required", path, message);
                if let Some(error) = self.errors.last_mut().filter(|error| error.keyword == "required") {
                    error.required = missing;
                }
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        let patterns = Self::property_patterns(schema);
        if let Some(additional) = schema.get("additionalProperties") {
            let mut extra = false;
            for (key, item) in object {
                let known = properties.is_some_and(|properties| properties.contains_key(key))
                    || patterns.iter().any(|(pattern, _)| pattern.is_match(key));
                if !known && !self.check(item, additional, &format!("{path}/{key}")) {
                    extra = true;
                }
            }
            if extra {
                ok &= self.add("additionalProperties", path, "must not have additional properties".into());
            }
        }
        // Draft 7's `dependencies` holds both forms: property lists and schemas.
        for keyword in ["dependentRequired", "dependencies", "dependentSchemas"] {
            let Some(Value::Object(dependent)) = schema.get(keyword) else { continue };
            for (property, dependencies) in dependent.iter().filter(|(property, _)| object.contains_key(*property)) {
                let Value::Array(names) = dependencies else {
                    if keyword == "dependentSchemas" {
                        ok &= self.evaluate(value, dependencies, path, evaluated, Evaluation::Full);
                    } else {
                        ok &= self.check(value, dependencies, path);
                    }
                    continue;
                };
                let names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
                if names.iter().any(|name| !object.contains_key(*name)) {
                    let message =
                        format!("must have properties {} when property {property} is present", names.join(", "));
                    ok &= self.add("dependentRequired", path, message);
                }
            }
        }
        for (pattern, property_schema) in &patterns {
            for (key, item) in object.iter().filter(|(key, _)| pattern.is_match(key)) {
                ok &= self.check(item, property_schema, &format!("{path}/{key}"));
            }
        }
        for (key, property_schema) in properties.into_iter().flatten() {
            if let Some(item) = object.get(key) {
                ok &= self.check(item, property_schema, &format!("{path}/{key}"));
            }
        }
        if let Some(names) = schema.get("propertyNames") {
            let invalid: Vec<&str> = object
                .keys()
                .filter(|key| !self.is_valid(&Value::String((*key).clone()), names))
                .map(String::as_str)
                .collect();
            if !invalid.is_empty() {
                ok &= self.add("propertyNames", path, format!("property names {} are invalid", invalid.join(", ")));
            }
        }
        let count = object.len() as f64;
        if let Some(limit) = schema.get("minProperties").and_then(Value::as_f64).filter(|limit| count < *limit) {
            ok &= self.add("minProperties", path, format!("must not have fewer than {} properties", js_number(limit)));
        }
        if let Some(limit) = schema.get("maxProperties").and_then(Value::as_f64).filter(|limit| count > *limit) {
            ok &= self.add("maxProperties", path, format!("must not have more than {} properties", js_number(limit)));
        }
        if ok && evaluated.indexes.is_some() {
            if schema.contains_key("additionalProperties") {
                evaluated.all = true;
            } else {
                for (index, key) in object.keys().enumerate() {
                    if properties.is_some_and(|properties| properties.contains_key(key))
                        || patterns.iter().any(|(pattern, _)| pattern.is_match(key))
                    {
                        evaluated.mark(index);
                    }
                }
            }
        }
        ok
    }

    fn check_array(
        &mut self,
        items: &[Value],
        schema: &Map<String, Value>,
        path: &str,
        evaluated: &mut Evaluated,
    ) -> bool {
        let mut ok = true;
        if let Some(contains) = schema.get("contains") {
            let mut matched = 0_usize;
            for (index, item) in items.iter().enumerate() {
                if self.is_valid(item, contains) {
                    matched += 1;
                    evaluated.mark(index);
                }
            }
            let matched = matched as f64;
            let min = schema.get("minContains").and_then(Value::as_f64).unwrap_or(1.0);
            if matched < min {
                ok &= self.add("contains", path, "must contain at least 1 valid item".into());
            }
            if let Some(max) = schema.get("maxContains").and_then(Value::as_f64).filter(|max| matched > *max) {
                ok &= self.add(
                    "maxContains",
                    path,
                    format!("must not contain more than {} matching items", js_number(max)),
                );
            }
        }
        let prefix = match schema.get("prefixItems") {
            Some(Value::Array(prefix)) => prefix.as_slice(),
            _ => &[],
        };
        match schema.get("items") {
            Some(Value::Array(tuple)) => {
                for (index, (item, item_schema)) in items.iter().zip(tuple).enumerate() {
                    ok &= self.check(item, item_schema, &format!("{path}/{index}"));
                    evaluated.mark(index);
                }
                if let Some(additional) = schema.get("additionalItems") {
                    for (index, item) in items.iter().enumerate().skip(tuple.len()) {
                        ok &= self.check(item, additional, &format!("{path}/{index}"));
                    }
                    evaluated.all = true;
                }
            }
            Some(item_schema) => {
                for (index, item) in items.iter().enumerate().skip(prefix.len()) {
                    ok &= self.check(item, item_schema, &format!("{path}/{index}"));
                }
                evaluated.all = true;
            }
            None => {}
        }
        let count = items.len() as f64;
        if let Some(limit) = schema.get("maxItems").and_then(Value::as_f64).filter(|limit| count > *limit) {
            ok &= self.add("maxItems", path, format!("must not have more than {} items", js_number(limit)));
        }
        if let Some(limit) = schema.get("minItems").and_then(Value::as_f64).filter(|limit| count < *limit) {
            ok &= self.add("minItems", path, format!("must not have fewer than {} items", js_number(limit)));
        }
        for (index, (item, item_schema)) in items.iter().zip(prefix).enumerate() {
            ok &= self.check(item, item_schema, &format!("{path}/{index}"));
            evaluated.mark(index);
        }
        if schema.get("uniqueItems") == Some(&Value::Bool(true))
            && (1..items.len()).any(|index| items[..index].iter().any(|earlier| json_equal(earlier, &items[index])))
        {
            ok &= self.add("uniqueItems", path, "must not have duplicate items".into());
        }
        ok
    }

    fn check_string(&mut self, text: &str, schema: &Map<String, Value>, path: &str) -> bool {
        let mut ok = true;
        let length = text.chars().count() as f64;
        if let Some(limit) = schema.get("maxLength").and_then(Value::as_f64).filter(|limit| length > *limit) {
            ok &= self.add("maxLength", path, format!("must not have more than {} characters", js_number(limit)));
        }
        if let Some(limit) = schema.get("minLength").and_then(Value::as_f64).filter(|limit| length < *limit) {
            ok &= self.add("minLength", path, format!("must not have fewer than {} characters", js_number(limit)));
        }
        if let Some(format) = schema.get("format").and_then(Value::as_str)
            && !test_format(format, text)
        {
            ok &= self.add("format", path, format!("must match format \"{format}\""));
        }
        if let Some(pattern) = schema.get("pattern").and_then(Value::as_str)
            && regex(pattern).is_some_and(|regex| !regex.is_match(text))
        {
            ok &= self.add("pattern", path, format!("must match pattern \"{pattern}\""));
        }
        ok
    }

    fn check_number(&mut self, number: f64, schema: &Map<String, Value>, path: &str) -> bool {
        let mut ok = true;
        let bound = |keyword: &str| schema.get(keyword).and_then(Value::as_f64);
        let checks: [BoundCheck; 4] = [
            ("exclusiveMaximum", "<", |value, limit| value < limit),
            ("exclusiveMinimum", ">", |value, limit| value > limit),
            ("maximum", "<=", |value, limit| value <= limit),
            ("minimum", ">=", |value, limit| value >= limit),
        ];
        for (keyword, comparison, passes) in checks {
            if let Some(limit) = bound(keyword).filter(|limit| !passes(number, *limit)) {
                ok &= self.add(keyword, path, format!("must be {comparison} {}", js_number(limit)));
            }
        }
        if let Some(divisor) = bound("multipleOf").filter(|divisor| !is_multiple(number, *divisor)) {
            ok &= self.add("multipleOf", path, format!("must be multiple of {}", js_number(divisor)));
        }
        ok
    }
}
