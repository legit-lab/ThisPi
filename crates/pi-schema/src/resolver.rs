use std::collections::HashMap;

use serde_json::Value;

const DEFAULT_BASE: &str = "https://json-schema.invalid/root.json";

const SINGLE: &[&str] = &[
    "additionalProperties",
    "propertyNames",
    "contains",
    "not",
    "if",
    "then",
    "else",
    "unevaluatedProperties",
    "unevaluatedItems",
    "additionalItems",
    "items",
];
const MAP: &[&str] = &["properties", "patternProperties", "dependencies", "dependentSchemas"];
const LIST: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems", "items"];

pub(crate) fn children(node: &Value) -> impl Iterator<Item = &Value> {
    SINGLE
        .iter()
        .filter_map(|key| node.get(*key))
        .filter(|node| !node.is_array())
        .chain(MAP.iter().filter_map(|key| node.get(*key)?.as_object()).flat_map(|map| map.values()))
        .chain(LIST.iter().filter_map(|key| node.get(*key)?.as_array()).flatten())
}

pub(crate) fn address(node: &Value) -> usize {
    std::ptr::from_ref(node).addr()
}

pub(crate) struct Resolver<'a> {
    bases: HashMap<usize, String>,
    resources: HashMap<String, &'a Value>,
    anchors: HashMap<String, &'a Value>,
    dynamic: HashMap<String, &'a Value>,
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(root: &'a Value) -> Self {
        let mut resolver = Self {
            bases: HashMap::new(),
            resources: HashMap::from([(DEFAULT_BASE.into(), root)]),
            anchors: HashMap::new(),
            dynamic: HashMap::new(),
        };
        resolver.index(root, DEFAULT_BASE);
        resolver
    }

    fn index(&mut self, node: &'a Value, parent: &str) {
        if !node.is_object() {
            return;
        }
        let id = node.get("$id").and_then(Value::as_str).map(|id| resolve_uri(id, parent));
        let base = id.as_deref().map_or(parent, document);
        if let Some(uri) = &id {
            self.resources.insert(base.into(), node);
            if uri.len() > base.len() + 1 {
                self.anchors.insert(uri.to_owned(), node);
            }
        }
        self.bases.insert(address(node), base.into());
        for keyword in ["$anchor", "$dynamicAnchor"] {
            if let Some(name) = node.get(keyword).and_then(Value::as_str) {
                let uri = format!("{base}#{name}");
                if keyword == "$dynamicAnchor" {
                    self.dynamic.insert(uri.clone(), node);
                }
                self.anchors.insert(uri, node);
            }
        }
        for child in children(node)
            .chain(
                ["$defs", "definitions"]
                    .into_iter()
                    .filter_map(|key| node.get(key)?.as_object())
                    .flat_map(|map| map.values()),
            )
            .chain(node.get("contentSchema"))
        {
            self.index(child, base);
        }
    }

    pub(crate) fn base(&self, node: &Value) -> &str {
        self.bases.get(&address(node)).map_or(DEFAULT_BASE, String::as_str)
    }

    pub(crate) fn is_resource(&self, node: &Value) -> bool {
        self.resources.get(self.base(node)).is_some_and(|root| std::ptr::eq(*root, node))
    }

    pub(crate) fn resolve(&self, node: &Value, reference: &str, scope: &[usize]) -> Option<&'a Value> {
        let uri = resolve_uri(reference, self.base(node));
        let (doc, fragment) = uri.split_once('#').unwrap_or((&uri, ""));
        let root = *self.resources.get(doc)?;
        let decoded = decode_fragment(fragment)?;
        if decoded.is_empty() {
            return Some(root);
        }
        if decoded.starts_with('/') {
            return root.pointer(&decoded);
        }
        let target = *self.anchors.get(&format!("{doc}#{decoded}"))?;
        if target.get("$dynamicAnchor").and_then(Value::as_str) == Some(fragment) {
            for base in scope.iter().filter_map(|id| self.bases.get(id)) {
                if let Some(target) = self.dynamic.get(&format!("{base}#{fragment}")) {
                    return Some(target);
                }
            }
        }
        Some(target)
    }
}

fn document(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(doc, _)| doc)
}

fn has_scheme(uri: &str) -> bool {
    uri.split_once(':').is_some_and(|(scheme, _)| {
        scheme.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && scheme.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    })
}

/// Resolve ordinary hierarchical paths and opaque identifiers without retrieving remote documents.
fn resolve_uri(reference: &str, base: &str) -> String {
    if reference.is_empty() || reference.starts_with('#') {
        return format!("{}{reference}", document(base));
    }
    let absolute = if has_scheme(reference) {
        reference.to_owned()
    } else if let Some((scheme, authority)) = base.split_once("://") {
        let origin_end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        let origin = &base[..scheme.len() + 3 + origin_end];
        let base_path = base[origin.len()..].split(['?', '#']).next().unwrap_or_default();
        if reference.starts_with("//") {
            format!("{scheme}:{reference}")
        } else if reference.starts_with('/') {
            format!("{origin}{reference}")
        } else if reference.starts_with('?') {
            format!("{origin}{base_path}{reference}")
        } else {
            let dir = base_path.rsplit_once('/').map_or("", |(dir, _)| dir);
            format!("{origin}{dir}/{reference}")
        }
    } else {
        return reference.to_owned();
    };
    let Some((scheme, host_and_path)) = absolute.split_once("://") else { return absolute };
    let end = host_and_path.find(['/', '?', '#']).unwrap_or(host_and_path.len());
    let (host, path) = host_and_path.split_at(end);
    let suffix = path.find(['?', '#']).unwrap_or(path.len());
    let (path, suffix) = path.split_at(suffix);
    let mut segments = Vec::new();
    for segment in path.strip_prefix('/').unwrap_or(path).split('/') {
        match segment {
            "." => {}
            ".." => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    if path.ends_with("/.") || path.ends_with("/..") {
        segments.push("");
    }
    format!("{scheme}://{host}/{}{suffix}", segments.join("/"))
}

fn decode_fragment(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut out = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            byte
        });
    }
    String::from_utf8(out).ok()
}
