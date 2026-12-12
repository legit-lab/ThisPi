use std::collections::HashSet;

use serde_json::Value;

use super::check::{Checker, Reference};
use super::explain::ValidationError;
use super::resolver::{address, children};

/// Tool schemas compile patterns before validating arguments, including unselected branches.
pub(crate) fn invalid_pattern(root: &Value, checker: &Checker<'_>) -> Option<ValidationError> {
    let mut visited = HashSet::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if !node.is_object() || !visited.insert(address(node)) {
            continue;
        }
        let pattern = node.get("pattern").and_then(Value::as_str).map(|pattern| ("pattern", pattern));
        let properties = node.get("patternProperties").and_then(Value::as_object).into_iter().flatten();
        let patterns =
            pattern.into_iter().chain(properties.map(|(pattern, _)| ("patternProperties", pattern.as_str())));
        for (keyword, pattern) in patterns {
            if regex::Regex::new(pattern).is_err() {
                return Some(ValidationError {
                    path: String::new(),
                    keyword,
                    message: format!("invalid or unsupported regex pattern {pattern:?}"),
                });
            }
        }
        pending.extend(children(node));
        for keyword in ["$ref", "$dynamicRef"] {
            if let Some(reference) = node.get(keyword).and_then(Value::as_str) {
                pending.extend(checker.resolve(node, reference, Reference::Static));
            }
        }
    }
    None
}
