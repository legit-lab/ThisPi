//! Autocomplete providers extensions stack with `ctx.ui.addAutocompleteProvider` (upstream
//! `autocompleteProviderWrappers`). The chain runs in JavaScript over a proxy of the built-in
//! provider; cursor columns cross as UTF-16 indices.

use std::rc::Rc;
use std::sync::{Arc, Weak};

#[cfg(feature = "compatibility")]
use pi_js::{HostValue, JsRef};
use pi_tui::AutocompleteItem;
#[cfg(feature = "compatibility")]
use pi_tui::autocomplete::apply_default_completion;
use pi_tui::autocomplete::{
    AutocompleteProvider, AutocompleteSuggestions, CompletionResult, SuggestionOptions, SuggestionsFuture,
};
use serde_json::{Value, json};

#[cfg(feature = "compatibility")]
use super::component::ComponentFactory;
use super::ops_ui::byte_to_utf16;
#[cfg(feature = "compatibility")]
use super::ops_ui::utf16_to_byte;
use super::runner::ExtensionRunner;

/// The provider of a chain of extension factories.
#[cfg(feature = "compatibility")]
pub struct JsAutocompleteProvider {
    host: JsRef,
    chain: JsRef,
    triggers: Vec<String>,
}

#[cfg(feature = "compatibility")]
impl JsAutocompleteProvider {
    /// Apply `factories` (all of one extension host) in order; `Err` when the host is gone or a
    /// factory throws.
    pub fn build(factories: &[ComponentFactory]) -> Result<Self, String> {
        let first = factories.first().ok_or("No autocomplete providers")?;
        let host = first.host()?;
        let ids: Vec<u64> = factories.iter().map(ComponentFactory::id).collect();
        let args = vec![HostValue::Json(json!(first.target())), HostValue::Json(json!(ids))];
        let chain = host
            .blocking_call_method_opt_ref("autocompleteChain", args)
            .map_err(|error| error.message)?
            .ok_or("The autocomplete chain is empty")?;
        let triggers = chain
            .blocking_get("triggerCharacters")
            .ok()
            .and_then(|value| serde_json::from_value::<Vec<String>>(value.into_json()).ok())
            .unwrap_or_default();
        Ok(Self { host, chain, triggers })
    }

    fn args(&self, method: &str, args: Value) -> Vec<HostValue> {
        vec![HostValue::Ref(self.chain.clone()), HostValue::Json(json!(method)), HostValue::Json(args)]
    }

    fn blocking(&self, method: &str, args: Value) -> Option<Value> {
        let result = self.host.blocking_call_method("autocomplete", self.args(method, args)).ok()?;
        Some(result.into_json()).filter(|value| !value.is_null())
    }
}

fn line(lines: &[String], index: usize) -> &str {
    lines.get(index).map_or("", String::as_str)
}

#[cfg(feature = "compatibility")]
fn item_json(item: &AutocompleteItem) -> Value {
    json!({"value": item.value, "label": item.label, "description": item.description})
}

/// `{ items, prefix }` from JavaScript.
pub(crate) fn parse_suggestions(value: &Value) -> Option<AutocompleteSuggestions> {
    let items = value["items"]
        .as_array()?
        .iter()
        .filter_map(|item| {
            let value = item["value"].as_str()?;
            let mut parsed = AutocompleteItem::new(value, item["label"].as_str().unwrap_or(value));
            parsed.description = item["description"].as_str().map(str::to_string);
            Some(parsed)
        })
        .collect();
    Some(AutocompleteSuggestions { items, prefix: value["prefix"].as_str().unwrap_or_default().to_string() })
}

#[cfg(feature = "compatibility")]
impl AutocompleteProvider for JsAutocompleteProvider {
    fn trigger_characters(&self) -> Vec<String> {
        self.triggers.clone()
    }

    fn get_suggestions(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        options: SuggestionOptions,
    ) -> SuggestionsFuture {
        let col = byte_to_utf16(line(lines, cursor_line), cursor_col);
        let args = self.args("getSuggestions", json!([lines, cursor_line, col, {"force": options.force}]));
        let host = self.host.clone();
        Box::pin(async move {
            let result = host.call_method("autocomplete", args).await.ok()?.into_json();
            if options.signal.is_aborted() {
                return None;
            }
            parse_suggestions(&result)
        })
    }

    fn apply_completion(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> CompletionResult {
        let col = byte_to_utf16(line(lines, cursor_line), cursor_col);
        let applied = self.blocking("applyCompletion", json!([lines, cursor_line, col, item_json(item), prefix]));
        let parsed = applied.and_then(|value| {
            let lines: Vec<String> = serde_json::from_value(value["lines"].clone()).ok()?;
            let cursor_line = value["cursorLine"].as_u64()? as usize;
            let cursor_col = utf16_to_byte(line(&lines, cursor_line), value["cursorCol"].as_u64()? as usize);
            Some(CompletionResult { lines, cursor_line, cursor_col })
        });
        parsed.unwrap_or_else(|| apply_default_completion(lines, cursor_line, cursor_col, item, prefix))
    }

    fn should_trigger_file_completion(&self, lines: &[String], cursor_line: usize, cursor_col: usize) -> bool {
        let col = byte_to_utf16(line(lines, cursor_line), cursor_col);
        let result = self.blocking("shouldTriggerFileCompletion", json!([lines, cursor_line, col]));
        result.and_then(|value| value.as_bool()).unwrap_or(true)
    }
}

struct NativeAutocomplete {
    runner: Weak<ExtensionRunner>,
    base: Rc<dyn AutocompleteProvider>,
}

pub(crate) fn native_provider(
    runner: Arc<ExtensionRunner>,
    base: Rc<dyn AutocompleteProvider>,
) -> Rc<dyn AutocompleteProvider> {
    Rc::new(NativeAutocomplete { runner: Arc::downgrade(&runner), base })
}

impl AutocompleteProvider for NativeAutocomplete {
    fn trigger_characters(&self) -> Vec<String> {
        let mut triggers = self.base.trigger_characters();
        if let Some(runner) = self.runner.upgrade() {
            triggers.extend(runner.native_host.triggers());
        }
        triggers.sort_unstable();
        triggers.dedup();
        triggers
    }

    fn get_suggestions(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        options: SuggestionOptions,
    ) -> SuggestionsFuture {
        let base = self.base.get_suggestions(lines, cursor_line, cursor_col, options.clone());
        let runner = self.runner.upgrade();
        let before = line(lines, cursor_line).get(..cursor_col).unwrap_or_default();
        let token = before.rsplit(char::is_whitespace).next().unwrap_or_default().to_string();
        let col = byte_to_utf16(line(lines, cursor_line), cursor_col);
        let params = json!({"lines": lines, "cursorLine": cursor_line, "cursorCol": col, "force": options.force});
        Box::pin(async move {
            if let Some(runner) = runner {
                let value = runner.native_host.suggest(&token, params).await;
                if options.signal.is_aborted() {
                    return None;
                }
                if let Some(mut found) = parse_suggestions(&value) {
                    if value["merge"] == true
                        && let Some(base) = base.await
                        && base.prefix == found.prefix
                    {
                        for item in base.items {
                            if !found.items.iter().any(|existing| existing.value == item.value) {
                                found.items.push(item);
                            }
                        }
                    }
                    return Some(found);
                }
            }
            base.await
        })
    }

    fn apply_completion(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> CompletionResult {
        self.base.apply_completion(lines, cursor_line, cursor_col, item, prefix)
    }

    fn should_trigger_file_completion(&self, lines: &[String], cursor_line: usize, cursor_col: usize) -> bool {
        self.base.should_trigger_file_completion(lines, cursor_line, cursor_col)
    }
}
