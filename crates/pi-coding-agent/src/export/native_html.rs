use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::ansi::escape_html;
use super::html::{SessionData, strip_sgr};
use super::session_file::iso_timestamp;
use super::theme::ExportTheme;

pub(super) fn generate(data: &SessionData, theme: &ExportTheme) -> String {
    let mut page = Page(String::from(concat!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"UTF-8\">\n",
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
        "<meta http-equiv=\"Content-Security-Policy\" ",
        "content=\"default-src 'none'; script-src 'none'; img-src data:; style-src 'unsafe-inline'; ",
        "base-uri 'none'; form-action 'none'\">\n",
        "<title>Session Export</title><style>\n:root {\n",
    )));
    page.theme(theme);
    page.raw(concat!("}\n", include_str!("assets/native.css"), "</style></head><body><main>\n"));
    page.header(data);
    page.transcript(data);
    page.raw("<details class=\"card\" id=\"session-data\"><summary>Session data (JSON)</summary>");
    page.json(&data.to_json());
    page.raw("</details></main></body></html>\n");
    page.0
}

/// Follow a selected leaf if available. Malformed or absent links cannot hide the remaining entries.
fn branch_indices(data: &SessionData) -> Vec<usize> {
    let by_id: HashMap<_, _> = data
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| Some((entry.get("id")?.as_str()?, index)))
        .collect();
    let mut branch = Vec::new();
    let mut visited = HashSet::new();
    let mut id = data.leaf_id.as_ref().and_then(Value::as_str);
    while let Some(&index) = id.and_then(|id| by_id.get(id)) {
        if !visited.insert(index) {
            break;
        }
        branch.push(index);
        id = data.entries[index].get("parentId").and_then(Value::as_str);
    }
    branch.reverse();
    branch
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

struct Page(String);

impl Page {
    fn raw(&mut self, html: &str) {
        self.0.push_str(html);
    }

    fn text(&mut self, text: &str) {
        self.raw(&escape_html(text));
    }

    fn block(&mut self, text: &str) {
        if !text.is_empty() {
            self.raw("<div class=\"text\">");
            self.text(text);
            self.raw("</div>\n");
        }
    }

    fn json(&mut self, value: &Value) {
        self.raw("<pre>");
        self.text(&serde_json::to_string_pretty(value).unwrap_or_default());
        self.raw("</pre>\n");
    }

    fn detail(&mut self, title: &str) {
        self.raw("<details><summary>");
        self.text(title);
        self.raw("</summary>");
    }

    fn theme(&mut self, theme: &ExportTheme) {
        let [page, card, info] = theme.backgrounds();
        for (key, value) in theme.colors.iter().map(|(key, value)| (key.as_str(), value.as_str())).chain([
            ("exportPageBg", page.as_str()),
            ("exportCardBg", card.as_str()),
            ("exportInfoBg", info.as_str()),
        ]) {
            // Only color-like tokens: no selectors, HTML boundaries, escapes or URLs.
            if !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"#(),.% +-".contains(&b))
            {
                self.raw("--");
                self.raw(key);
                self.raw(": ");
                self.raw(value);
                self.raw(";\n");
            }
        }
    }

    fn metadata(&mut self, label: &str, value: &str) {
        if !value.is_empty() {
            self.raw("<div class=\"metadata\">");
            self.text(label);
            self.text(value);
            self.raw("</div>\n");
        }
    }

    fn header(&mut self, data: &SessionData) {
        self.raw("<header><h1>Session Export</h1>");
        for (key, label) in [("id", "Session: "), ("timestamp", "Date: "), ("cwd", "Working directory: ")] {
            if let Some(value) = data.header.get(key).and_then(Value::as_str) {
                self.metadata(label, value);
            }
        }
        if let Some(name) = data.entries.iter().rev().find(|entry| field(entry, "type") == "session_info") {
            self.metadata("Name: ", field(name, "name"));
        }
        if let Some(prompt) = &data.system_prompt {
            self.detail("System Prompt");
            self.block(prompt);
            self.raw("</details>");
        }
        if let Some(tools) = data.tools.as_ref().filter(|tools| !tools.is_empty()) {
            self.detail("Available Tools");
            for tool in tools {
                self.detail(&tool.name);
                self.block(tool.description.as_deref().unwrap_or_default());
                self.json(&tool.parameters);
                self.raw("</details>");
            }
            self.raw("</details>");
        }
        self.raw("</header>\n");
    }

    fn transcript(&mut self, data: &SessionData) {
        let branch = branch_indices(data);
        if branch.is_empty() {
            self.raw("<section><h2>Transcript</h2>");
            for entry in &data.entries {
                self.entry(entry);
            }
            self.raw("</section>");
            return;
        }
        self.raw("<section><h2>Active branch</h2>");
        for &index in &branch {
            self.entry(&data.entries[index]);
        }
        self.raw("</section>");
        if branch.len() < data.entries.len() {
            let active: HashSet<_> = branch.into_iter().collect();
            self.raw("<details class=\"card\"><summary>Other session entries</summary>");
            for (index, entry) in data.entries.iter().enumerate() {
                if !active.contains(&index) {
                    self.entry(entry);
                }
            }
            self.raw("</details>");
        }
    }

    fn entry(&mut self, entry: &Value) {
        let kind = field(entry, "type");
        let message = entry.get("message").filter(|_| kind == "message");
        let (class, title) = match message.map(|msg| field(msg, "role")) {
            Some("user") => ("user", "User"),
            Some("assistant") => ("assistant", "Assistant"),
            Some("toolResult") => ("tool", "Tool result"),
            Some("bashExecution") => ("tool", "Bash"),
            Some("system") => ("info", "System"),
            Some("custom" | "hookMessage") => ("info", "Custom message"),
            Some("") => ("info", "Message"),
            Some(role) => ("info", role),
            None => (
                "info",
                match kind {
                    "custom_message" => "Custom message",
                    "branch_summary" => "Branch summary",
                    "compaction" => "Compaction",
                    "model_change" => "Model change",
                    "" => "Entry",
                    other => other,
                },
            ),
        };
        self.raw("<article class=\"");
        self.raw(class);
        self.raw("\"><h3>");
        self.text(title);
        self.raw("</h3>");
        self.metadata("", field(entry, "timestamp"));
        self.metadata("Entry: ", field(entry, "id"));
        self.metadata("Parent: ", field(entry, "parentId"));
        match (message, kind) {
            (Some(msg), _) => self.message(msg),
            (None, "custom_message") => {
                self.metadata("Type: ", field(entry, "customType"));
                self.content(&entry["content"]);
            }
            (None, "branch_summary" | "compaction") => {
                self.detail("Summary");
                self.block(field(entry, "summary"));
                self.payload(entry, "systemMessage", "Compacted system state");
                self.raw("</details>");
            }
            (None, "model_change") => {
                self.metadata("Provider: ", field(entry, "provider"));
                self.metadata("Model: ", field(entry, "modelId"));
            }
            (None, _) => {
                self.detail("Entry data");
                self.json(entry);
                self.raw("</details>");
            }
        }
        self.raw("</article>\n");
    }

    fn message(&mut self, message: &Value) {
        self.metadata("Provider: ", field(message, "provider"));
        self.metadata("Model: ", field(message, "model"));
        self.metadata("Type: ", field(message, "customType"));
        if let Some(timestamp) = message["timestamp"].as_i64() {
            self.metadata("", &iso_timestamp(timestamp));
        }
        match field(message, "role") {
            "toolResult" => {
                self.detail(&format!("Result: {}", field(message, "toolName")));
                self.metadata("Call ID: ", field(message, "toolCallId"));
                if message["isError"].as_bool() == Some(true) {
                    self.raw("<p class=\"error\">Tool reported an error</p>");
                }
                self.content(&message["content"]);
                self.payload(message, "details", "Details");
                self.raw("</details>");
            }
            "bashExecution" => {
                self.detail("Command and output");
                self.block(&format!("$ {}", field(message, "command")));
                self.raw("<pre>");
                self.text(&strip_sgr(field(message, "output")));
                self.raw("</pre>");
                if message["cancelled"].as_bool() == Some(true) {
                    self.raw("<p class=\"error\">Cancelled</p>");
                }
                self.payload(message, "exitCode", "Exit code");
                self.raw("</details>");
            }
            "system" => {
                self.detail("System Prompt / Update");
                self.content(&message["content"]);
                for (key, label) in
                    [("sections", "Prompt sections"), ("toolsAdded", "Tools added"), ("toolsRemoved", "Tools removed")]
                {
                    self.payload(message, key, label);
                }
                self.raw("</details>");
            }
            _ => self.content(&message["content"]),
        }
        self.metadata("Stop reason: ", field(message, "stopReason"));
        self.metadata("Error: ", field(message, "errorMessage"));
        self.payload(message, "usage", "Usage");
    }

    fn payload(&mut self, value: &Value, key: &str, label: &str) {
        if let Some(payload) = value.get(key).filter(|payload| !payload.is_null()) {
            self.detail(label);
            self.json(payload);
            self.raw("</details>");
        }
    }

    fn content(&mut self, content: &Value) {
        match content {
            Value::String(text) => self.block(text),
            Value::Array(blocks) => {
                for block in blocks {
                    match field(block, "type") {
                        "text" => self.block(field(block, "text")),
                        "thinking" => {
                            self.detail("Thinking");
                            self.block(field(block, "thinking"));
                            self.raw("</details>");
                        }
                        "toolCall" => {
                            self.detail(&format!("Tool call: {}", field(block, "name")));
                            self.metadata("Call ID: ", field(block, "id"));
                            self.json(&block["arguments"]);
                            self.raw("</details>");
                        }
                        "image" => self.image(block),
                        _ => self.json(block),
                    }
                }
            }
            Value::Null => {}
            other => self.json(other),
        }
    }

    fn image(&mut self, block: &Value) {
        let mime = field(block, "mimeType");
        let data = field(block, "data");
        if matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif" | "image/bmp")
            && !data.is_empty()
            && data.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        {
            self.raw("<img alt=\"Session attachment\" loading=\"lazy\" src=\"data:");
            self.raw(mime);
            self.raw(";base64,");
            self.raw(data);
            self.raw("\">\n");
        } else {
            self.metadata("Image not embedded: ", if mime.is_empty() { "unknown MIME type" } else { mime });
        }
    }
}
