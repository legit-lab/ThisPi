//! JSON schemas for the Swarm tools (`swarm`, `post_message`, `read_board`, `swarm_wait`, `update_overview`).

use serde_json::{Value, json};

pub fn swarm_tool_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["status", "models", "add", "model", "kill", "title", "channel"],
                "description": "What to do: status, models, add, model, kill, title, or channel."
            },
            "name": {
                "type": "string",
                "description": "Roster name of the worker, for add, model, kill, and channel subscribe/unsubscribe (or base name when n > 1 or tasks is set). Lowercase, starting with a letter or digit, up to 24 of a-z, 0-9, - and _; not all, coordinator, or coordinator-*."
            },
            "brief": {
                "type": "string",
                "description": "The worker's assignment, for add: what it owns and what done looks like. Posted publicly on the board."
            },
            "model": {
                "type": "string",
                "description": "Model to pin this worker to, for add and model (provider/id or id). Leave unset to use your own model unless the user asks for another."
            },
            "workspace": {
                "type": "string",
                "enum": ["inherit", "share", "branch"],
                "description": "Where each worker works, for add. inherit (default) is your own workspace; share gives a detached git worktree; branch creates a git worktree on a new branch, both from HEAD."
            },
            "fork": {
                "type": "string",
                "description": "Optional roster name of an existing member (or \"coordinator\") whose conversation history the new worker forks from instead of starting fresh."
            },
            "n": {
                "type": "integer",
                "minimum": 1,
                "maximum": 8,
                "description": "Optional number of homogeneous copies to spawn (<name>-1 through <name>-<n>) when the user explicitly asks for multiple copies."
            },
            "tasks": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Optional per-worker slice targets for add when spawning a sharded group (<name>-1 through <name>-<len(tasks)>), each combined with the shared brief."
            },
            "title": {
                "type": "string",
                "description": "A short title for the swarm, for title."
            },
            "all": {
                "type": "boolean",
                "description": "For models: list every available model, not just the top suggestions."
            },
            "channels": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Optional channels for add (first channel holds the brief and is the worker's home channel)."
            },
            "op": {
                "type": "string",
                "enum": ["create", "list", "subscribe", "unsubscribe", "archive"],
                "description": "For action:\"channel\": channel operation."
            },
            "channel": {
                "type": "string",
                "description": "Channel name for action:\"channel\"."
            },
            "topic": {
                "type": "string",
                "description": "Channel topic for action:\"channel\", op:\"create\"."
            }
        },
        "required": ["action"]
    })
}

pub fn post_message_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "text": {
                "type": "string",
                "description": "The message to post."
            },
            "channel": {
                "type": "string",
                "description": "Optional channel name (defaults to your home channel, or main)."
            }
        },
        "required": ["text"]
    })
}

pub fn read_board_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "since": {
                "type": "integer",
                "description": "Return the oldest messages after this sequence number, rather than the most recent ones."
            },
            "limit": {
                "type": "integer",
                "description": "Most messages to return. Default: 20."
            },
            "seqs": {
                "type": "array",
                "items": { "type": "integer" },
                "description": "Return exactly these messages, by sequence number, ignoring `since` and `limit`."
            },
            "channel": {
                "type": "string",
                "description": "Read one channel, `*` for all channels, or omit for your own view."
            },
            "status": {
                "type": "boolean",
                "description": "Return the roster table instead of messages: each member's state, what it is parked on, and its last post."
            }
        }
    })
}

pub fn swarm_wait_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "since": {
                "type": "integer",
                "description": "Wake for messages after this sequence number. Pass the last one you have seen — not the board's head — so that a message posted while you were working wakes you instead of being slept through. Zero waits for the whole board."
            },
            "mentions_only": {
                "type": "boolean",
                "description": "Whether to wake only for a message that calls on you by name, prefix, `@all`, or `@#<channel>`. True by default. Pass false to wake for anything posted in your visible channels."
            }
        },
        "required": ["since"]
    })
}

pub fn update_overview_schema() -> Value {
    let ref_schema = json!({
        "type": "object",
        "properties": {
            "seq": { "type": "integer" },
            "member": { "type": "string" }
        }
    });
    json!({
        "type": "object",
        "properties": {
            "version": { "type": "integer", "enum": [1] },
            "as_of_seq": { "type": "integer", "description": "Highest board sequence number reflected in this overview." },
            "updated_at": { "type": "string", "description": "Optional UTC ISO-8601 timestamp." },
            "headline": { "type": "string", "description": "One-sentence summary of the swarm goal and current phase." },
            "phase": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" },
                    "index": { "type": "integer" },
                    "total": { "type": "integer" }
                },
                "required": ["label", "index", "total"]
            },
            "attention": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "kind": { "type": "string", "enum": ["decision", "failure", "review", "stuck", "quota", "error", "fyi"] },
                        "severity": { "type": "string", "enum": ["high", "med", "low"] },
                        "title": { "type": "string" },
                        "why": { "type": "string" },
                        "refs": { "type": "array", "items": ref_schema }
                    },
                    "required": ["id", "kind", "severity", "title", "refs"]
                }
            },
            "workstreams": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "owners": { "type": "array", "items": { "type": "string" } },
                        "state": { "type": "string", "enum": ["queued", "active", "blocked", "review", "done", "failed"] },
                        "note": { "type": "string" },
                        "refs": { "type": "array", "items": ref_schema }
                    },
                    "required": ["id", "title", "state", "refs"]
                }
            },
            "milestones": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "text": { "type": "string" },
                        "refs": { "type": "array", "items": ref_schema }
                    },
                    "required": ["id", "text", "refs"]
                }
            },
            "risks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "text": { "type": "string" },
                        "refs": { "type": "array", "items": ref_schema }
                    },
                    "required": ["id", "text", "refs"]
                }
            },
            "feedback_ack": {
                "type": "object",
                "properties": {
                    "through_seq": { "type": "integer" },
                    "text": { "type": "string" }
                },
                "required": ["through_seq", "text"]
            },
            "preference": {
                "type": "string",
                "description": "Optional user preference rule to append to prefs.md."
            }
        },
        "required": ["as_of_seq", "headline"]
    })
}
