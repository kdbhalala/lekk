//! Transcript formats that share the chat protocol but do not use Claude or Codex records.

use serde_json::Value;

use crate::chat::{clip, joined_text, patch_summary, tool_summary, Message};

fn text(role: &str, value: &Value) -> Option<Message> {
    let text = joined_text(value);
    (!text.trim().is_empty()).then(|| (role.into(), "text", text, None))
}

fn tool(role: &str, name: &Value, input: &Value) -> Message {
    // Copilot sends apply_patch a raw patch: show it as an Edit of its files.
    if let Some(summary) = (name == "apply_patch").then(|| input.as_str().and_then(patch_summary)).flatten() {
        return (role.into(), "tool_use", clip(&summary, 200), Some("Edit".into()));
    }
    let args = input.as_str().and_then(|s| serde_json::from_str(s).ok());
    (
        role.into(),
        "tool_use",
        tool_summary(args.as_ref().unwrap_or(input)),
        Some(name.as_str().unwrap_or("tool").into()),
    )
}

fn result(value: &Value) -> Message {
    let output = joined_text(value);
    let output = if output.is_empty() && !value.is_null() {
        value.to_string()
    } else {
        output
    };
    ("tool".into(), "tool_result", clip(&output, 2000), None)
}

fn blocks(role: &str, content: &Value) -> Vec<Message> {
    if !content.is_array() {
        return text(role, content).into_iter().collect();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| match b["type"].as_str()? {
            "text" => text(role, &b["text"]),
            "tool_use" => Some(tool(role, &b["name"], &b["input"])),
            "toolCall" => Some(tool(role, &b["name"], &b["arguments"])),
            "tool_result" => Some(result(&b["content"])),
            "image" | "image_url" => Some((role.into(), "text", "[image]".into(), None)),
            _ => None,
        })
        .collect()
}

fn agy(row: &Value) -> Option<Message> {
    let step = &row["step_index"];
    if !step.is_u64()
        && !step
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let content = row["content"].as_str()?;
    let (role, content) = match (row["source"].as_str()?, row["type"].as_str()?) {
        ("USER" | "USER_EXPLICIT", "USER_INPUT" | "REQUEST") => (
            "user",
            content
                .split_once("<USER_REQUEST>")
                .and_then(|(_, rest)| rest.split_once("</USER_REQUEST>"))
                .map_or(content, |(request, _)| request),
        ),
        ("MODEL", "PLANNER_RESPONSE") => ("assistant", content),
        _ => return None,
    };
    (!content.trim().is_empty()).then(|| (role.into(), "text", content.trim().into(), None))
}

fn copilot(row: &Value) -> Vec<Message> {
    let data = &row["data"];
    if row["agentId"].is_string() || data["parentToolCallId"].is_string() {
        return Vec::new();
    }
    match row["type"].as_str() {
        Some("user.message")
            if !data["source"]
                .as_str()
                .is_some_and(|s| s.starts_with("agent-")) =>
        {
            text("user", &data["content"]).into_iter().collect()
        }
        Some("assistant.message") => text("assistant", &data["content"])
            .into_iter()
            .chain(
                data["toolRequests"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| tool("assistant", &r["name"], &r["arguments"])),
            )
            .collect(),
        Some("tool.execution_complete") => {
            let output = data["result"]
                .get("content")
                .or_else(|| data.get("result"))
                .or_else(|| data["error"].get("message"));
            output.map(result).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

fn grok(row: &Value) -> Vec<Message> {
    let role = row["type"].as_str().or_else(|| row["role"].as_str());
    match role {
        Some(role @ ("user" | "assistant")) => {
            let body = row.get("message").unwrap_or(row);
            let mut out = blocks(role, &body["content"]);
            out.extend(
                body["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| {
                        let call = t.get("function").unwrap_or(t);
                        tool(role, &call["name"], &call["arguments"])
                    }),
            );
            out
        }
        Some("tool_call" | "backend_tool_call") => vec![tool(
            "assistant",
            &row["name"],
            row.get("arguments").unwrap_or(&row["input"]),
        )],
        Some("tool_result") => vec![result(
            row.get("content")
                .or_else(|| row.get("output"))
                .unwrap_or(&row["result"]),
        )],
        _ => Vec::new(),
    }
}

pub(crate) fn jsonl(row: &Value) -> Vec<Message> {
    if row.get("step_index").is_some() {
        return agy(row).into_iter().collect();
    }
    match row["type"].as_str() {
        Some("user.message" | "assistant.message" | "tool.execution_complete") => copilot(row),
        Some("context.append_message")
            if row["message"]["origin"]["kind"] == "user" && row["message"]["role"] == "user" =>
        {
            blocks("user", &row["message"]["content"])
        }
        Some("context.append_loop_event")
            if row["event"]["type"] == "content.part" && row["event"]["part"]["type"] == "text" =>
        {
            text("assistant", &row["event"]["part"]["text"])
                .into_iter()
                .collect()
        }
        Some("message") => {
            let m = &row["message"];
            match m["role"].as_str() {
                Some(role @ ("assistant" | "user"))
                    if !matches!(m["visibility"].as_str(), Some("user_only" | "llm_only")) =>
                {
                    blocks(role, &m["content"])
                }
                Some("toolResult") => vec![result(&m["content"])],
                Some("bashExecution" | "pythonExecution") => vec![result(&m["output"])],
                _ => Vec::new(),
            }
        }
        Some("custom_message") if row["display"] == true => blocks("system", &row["content"]),
        _ => grok(row),
    }
}

pub(crate) fn opencode(role: &str, part: &Value) -> Option<Message> {
    match part["type"].as_str()? {
        "text" if part["synthetic"] != true && part["ignored"] != true => text(role, &part["text"]),
        "tool"
            if matches!(
                part["state"]["status"].as_str(),
                Some("completed" | "error")
            ) =>
        {
            let state = &part["state"];
            let output = state
                .get("output")
                .or_else(|| state.get("content"))
                .or_else(|| state.get("error"))
                .unwrap_or(&Value::Null);
            let mut message = result(output);
            message.3 = part["tool"]
                .as_str()
                .or_else(|| part["name"].as_str())
                .map(str::to_owned);
            Some(message)
        }
        "file" => Some((role.into(), "text", "[file]".into(), None)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_agent_formats() {
        for (fixture, role, expected) in [
            (
                json!({"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>hello</USER_REQUEST>"}),
                "user",
                "hello",
            ),
            (
                json!({"type":"assistant.message","data":{"content":"hello"}}),
                "assistant",
                "hello",
            ),
            (
                json!({"role":"assistant","message":{"content":"hello"}}),
                "assistant",
                "hello",
            ),
            (
                json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}),
                "assistant",
                "hello",
            ),
            (
                json!({"type":"message","id":"1","message":{"role":"user","visibility":"all","content":"hello"}}),
                "user",
                "hello",
            ),
            (
                json!({"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"hello"}}}),
                "assistant",
                "hello",
            ),
        ] {
            assert_eq!(
                jsonl(&fixture),
                vec![(role.into(), "text", expected.into(), None)],
                "{fixture}"
            );
        }
        assert!(jsonl(
            &json!({"type":"assistant.message","agentId":"child","data":{"content":"hide"}})
        )
        .is_empty());
        assert!(jsonl(&json!({"type":"message","message":{"role":"user","visibility":"llm_only","content":"hide"}})).is_empty());
    }

    #[test]
    fn copilot_patches_read_as_edits() {
        let patch = "*** Begin Patch\n*** Add File: /r/notes.txt\n+alpha\n+beta\n*** Update File: /r/README.md\n@@\n-# rdemo\n+# Remote demo\n*** End Patch\n";
        let row = json!({"type":"assistant.message","data":{"content":"","toolRequests":[{"name":"apply_patch","arguments":patch}]}});
        assert_eq!(jsonl(&row), vec![("assistant".into(), "tool_use", "/r/notes.txt +2, /r/README.md +1 -1".into(), Some("Edit".into()))]);
        assert_eq!(patch_summary("*** Update File: a\n*** Move to: b\n-x"), Some("b -1".into()));
        assert_eq!(patch_summary("no files"), None);
    }
}
