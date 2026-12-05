use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Default)]
pub(crate) struct Cursor {
    offset: u64,
    seq: u64,
    partial: Vec<u8>,
    model: String,
    /// Inside a line longer than `LINE_LIMIT`; drop bytes up to its newline.
    skipping: bool,
}

/// The longest transcript line kept in memory. A longer one is skipped, not buffered.
pub(crate) const LINE_LIMIT: u64 = 16 << 20;

/// Read one line, newline included, into `line`. Returns false at the end. A line over
/// `LINE_LIMIT` is an `InvalidData` error that leaves the reader inside it.
pub(crate) fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    let count = reader.take(LINE_LIMIT + 1).read_until(b'\n', line)?;
    if line.len() as u64 > LINE_LIMIT {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    Ok(count > 0)
}

impl Cursor {
    pub(crate) fn skip_file(&mut self) {
        self.offset = 0;
        self.partial.clear();
        self.skipping = false;
    }

    pub(crate) fn read(&mut self, path: &Path, mut emit: impl FnMut(Value)) -> io::Result<()> {
        self.read_while(path, |message| {
            emit(message);
            true
        })
    }

    fn read_while(&mut self, path: &Path, mut emit: impl FnMut(Value) -> bool) -> io::Result<()> {
        let mut file = match File::open(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = std::mem::take(&mut self.partial);
        loop {
            // `line` never exceeds the limit, so the reader takes at least one byte.
            let room = LINE_LIMIT + 1 - line.len() as u64;
            let count = (&mut reader).take(room).read_until(b'\n', &mut line)?;
            self.offset += count as u64;
            if line.last() != Some(&b'\n') {
                if line.len() as u64 > LINE_LIMIT {
                    line.clear();
                    self.skipping = true;
                    continue;
                }
                if !line.is_empty() {
                    self.partial = line;
                }
                break;
            }
            if std::mem::take(&mut self.skipping) {
                line.clear();
                continue;
            }
            let parsed = serde_json::from_slice::<Value>(&line);
            line.clear();
            let Ok(row) = parsed else {
                continue;
            };
            if let Some(model) = transcript_model(&row).filter(|model| *model != self.model) {
                self.model = model.to_owned();
                self.seq += 1;
                if !emit(wire(self.seq, ("assistant".into(), "model", model.into(), None))) {
                    return Ok(());
                }
            }
            for (role, kind, text, tool) in row_messages(&row) {
                self.seq += 1;
                let m = wire(self.seq, (role, kind, text, tool));
                if !emit(m) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// One chat message: role, kind, text and tool name.
pub(crate) type Message = (String, &'static str, String, Option<String>);

/// Messages in one transcript row. Claude Code rows have `type` user or assistant; Codex rows are `response_item`.
fn row_messages(row: &Value) -> Vec<Message> {
    if row["type"] == "response_item" {
        return codex_messages(&row["payload"]).into_iter().collect();
    }
    let Some(role @ ("assistant" | "user")) = row["type"].as_str() else {
        return crate::chat_formats::jsonl(row);
    };
    let mut out = Vec::new();
    let mut message = |kind, text: String, tool: Option<&str>| {
        out.push((role.to_string(), kind, text, tool.map(str::to_owned)))
    };
    let content = &row["message"]["content"];
    if let Some(s) = content.as_str() {
        message("text", unwrap_paste(s), None);
    }
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => {
                if let Some(s) = block["text"].as_str() {
                    message("text", unwrap_paste(s), None)
                }
            }
            Some("tool_use") => message(
                "tool_use",
                tool_summary(&block["input"]),
                Some(block["name"].as_str().unwrap_or("")),
            ),
            Some("tool_result") => message("tool_result", clip(&joined_text(&block["content"]), 2000), None),
            _ => {}
        }
    }
    if out.is_empty() { crate::chat_formats::jsonl(row) } else { out }
}

fn transcript_model(row: &Value) -> Option<&str> {
    let model = match row["type"].as_str()? {
        "assistant" => row["message"]["model"].as_str()?,
        "turn_context" => row["payload"]["model"].as_str()?,
        _ => return None,
    };
    (!model.is_empty() && model.len() <= 100 && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b)))
        .then_some(model)
}

/// Claude Code stores pasted prompts inside `<pasted_content id="…">` marker lines; show only the text.
fn unwrap_paste(text: &str) -> String {
    let is_marker = |line: &str| {
        let line = line.trim();
        (line.starts_with("<pasted_content id=") || line.starts_with("</pasted_content id="))
            && line.ends_with('>')
    };
    if !text.lines().any(is_marker) {
        return text.into();
    }
    text.lines().filter(|l| !is_marker(l)).collect::<Vec<_>>().join("\n").trim().into()
}

/// A Codex `response_item` payload. Developer messages, reasoning and injected context are skipped.
fn codex_messages(p: &Value) -> Option<Message> {
    match p["type"].as_str()? {
        "message" => {
            let role = p["role"].as_str().filter(|r| matches!(*r, "user" | "assistant"))?;
            let text = joined_text(&p["content"]);
            // Codex adds AGENTS.md and <environment_context> as user messages.
            if role == "user" && (text.starts_with('<') || text.starts_with("# AGENTS.md")) {
                return None;
            }
            Some((role.into(), "text", text, None))
        }
        "function_call" | "custom_tool_call" => {
            let (name, summary) = codex_tool(p);
            Some(("assistant".into(), "tool_use", summary, Some(name)))
        }
        "function_call_output" | "custom_tool_call_output" => {
            Some(("user".into(), "tool_result", clip(&codex_output(&p["output"]), 2000), None))
        }
        _ => None,
    }
}

/// Codex code-mode output: a "Script completed" header part, then JSON parts that hold the command output.
/// Show only that output; other shapes keep their plain text.
fn codex_output(output: &Value) -> String {
    let Some(parts) = output.as_array() else { return joined_text(output) };
    parts.iter().filter_map(|b| {
        let text = b["text"].as_str()?;
        if text.starts_with("Script completed") {
            return None;
        }
        // A JSON part carries the output, an error, or nothing worth showing, as `{}` after a patch.
        let Ok(json @ Value::Object(_)) = serde_json::from_str::<Value>(text) else {
            return Some(text.trim_end().to_owned());
        };
        let inner = [&json["output"], &json["value"]["output"], &json["error"]]
            .into_iter().find_map(Value::as_str)?;
        Some(inner.trim_end().to_owned())
    }).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
}

fn codex_tool(p: &Value) -> (String, String) {
    let mut name = p["name"].as_str().unwrap_or("");
    let args = p["arguments"].as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| p["arguments"].clone());
    let mut input = p["input"].as_str().unwrap_or("");
    if name == "exec" {
        if let Some((tool, source)) = input.split("tools.").skip(1).find_map(|call| {
            let (tool, source) = call.split_once('(')?;
            matches!(tool, "exec_command" | "shell" | "apply_patch" | "view_image" | "read_file" | "view_file").then_some((tool, source))
        }) {
            name = tool;
            input = source;
        }
    }
    let field = |names: &[&str]| {
        names.iter().find_map(|key| {
            args[*key].as_str().map(str::to_owned).or_else(|| {
                let (_, rest) = input.split_once(key)?;
                source_string(rest.trim_start_matches(['"', '\'']).trim_start().strip_prefix(':')?)
            })
        })
    };
    let plain = match name {
        "exec_command" | "shell" | "shell_command" | "exec" =>
            field(&["cmd", "command"]).map(|s| ("Bash", s)),
        "read" | "view" | "read_file" | "view_file" | "view_image" =>
            field(&["file_path", "path"]).map(|s| ("Read", s)),
        "apply_patch" => {
            let patch = field(&["patch"]).or_else(|| source_string(input))
                .unwrap_or_else(|| input.to_owned());
            patch_summary(&patch).map(|s| ("Edit", s))
        }
        _ => None,
    };
    let (tool, summary) = plain.unwrap_or_else(|| {
        let value = if args.is_null() { json!(input) } else { args };
        (name, value.to_string())
    });
    (tool.to_owned(), clip(&summary, 200))
}

/// "notes.txt +2, README.md +1 -1" for an apply_patch body: each file with its added and removed
/// line counts. `None` when the patch names no file.
pub(crate) fn patch_summary(patch: &str) -> Option<String> {
    let mut files: Vec<(&str, usize, usize)> = Vec::new();
    for line in patch.lines() {
        let header = ["*** Add File: ", "*** Update File: ", "*** Delete File: "]
            .iter().find_map(|prefix| line.strip_prefix(prefix));
        match (header, line.strip_prefix("*** Move to: "), files.last_mut()) {
            (Some(path), _, _) => files.push((path.trim(), 0, 0)),
            (None, Some(to), Some(file)) => file.0 = to.trim(),
            (None, None, Some(file)) if line.starts_with('+') => file.1 += 1,
            (None, None, Some(file)) if line.starts_with('-') => file.2 += 1,
            _ => {}
        }
    }
    let parts: Vec<String> = files.iter().map(|&(path, added, removed)| {
        let mut part = path.to_owned();
        if added > 0 {
            part += &format!(" +{added}");
        }
        if removed > 0 {
            part += &format!(" -{removed}");
        }
        part
    }).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Read a quoted literal from a rollout. Template substitutions stay as source text.
fn source_string(source: &str) -> Option<String> {
    let source = source.trim_start();
    let quote = source.chars().next()?;
    if !matches!(quote, '"' | '\'' | '`') {
        return None;
    }
    let mut chars = source[1..].char_indices();
    let mut out = String::new();
    while let Some((at, ch)) = chars.next() {
        match ch {
            ch if ch == quote => {
                return if quote == '"' {
                    serde_json::from_str(&source[..at + 2]).ok()
                } else {
                    Some(out)
                };
            }
            '\\' => out.push(match chars.next()?.1 {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                ch => ch,
            }),
            ch => out.push(ch),
        }
    }
    None
}

/// First line of the most telling input field, or the whole input as JSON.
pub(crate) fn tool_summary(input: &Value) -> String {
    let summary = ["command", "cmd", "file_path", "path", "pattern", "query"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| input.to_string());
    clip(summary.lines().next().unwrap_or(""), 200)
}

/// A string, or the `text` fields of an array of blocks joined by newlines.
pub(crate) fn joined_text(content: &Value) -> String {
    content.as_str().map(str::to_owned).unwrap_or_else(|| {
        content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.into(),
        Some((end, _)) => {
            let mut out = text[..end].to_owned();
            out.pop();
            out.push('…');
            out
        }
    }
}

/// Find a case-insensitive match and take up to 160 original characters around it.
fn snippet(text: &str, query: &str) -> Option<String> {
    let folded = text.to_lowercase();
    let start = folded.find(query)?;
    let end = start + query.len();
    let mut offset = 0;
    let mut first = None;
    let mut last = 0;
    for (index, ch) in text.chars().enumerate() {
        offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if offset > start {
            first.get_or_insert(index);
        }
        last = index + 1;
        if offset >= end {
            break;
        }
    }
    let first = first?;
    let center = first + (last - first).min(160) / 2;
    let count = text.chars().count();
    let left = center.saturating_sub(80).min(count.saturating_sub(160));
    Some(text.chars().skip(left).take(160).collect())
}

/// Hits for `query` in each agent's chat, read with the same readers as the Chat tab.
pub(crate) fn search(
    chats: &[(String, crate::chat_source::Source)],
    query: &str,
    limit: u32,
) -> io::Result<Vec<Value>> {
    let query = query.to_lowercase();
    let mut hits = Vec::new();
    if query.is_empty() {
        return Ok(hits);
    }
    for (id, source) in chats {
        if hits.len() >= limit as usize {
            break;
        }
        each(source, |message| {
            if message["kind"] == "model" {
                return true;
            }
            if let Some(snippet) = message["text"].as_str().and_then(|s| snippet(s, &query)) {
                hits.push(json!({
                    "agent_id": id, "seq": message["seq"], "role": message["role"],
                    "kind": message["kind"], "snippet": snippet,
                }));
            }
            hits.len() < limit as usize
        })?;
    }
    Ok(hits)
}

fn wire(seq: u64, (role, kind, text, tool): Message) -> Value {
    let mut value = json!({"seq":seq,"role":role,"kind":kind,"text":text});
    if let Some(tool) = tool {
        value["tool"] = json!(tool);
    }
    value
}

/// Every message of one chat in order, numbered as the Chat tab numbers them, until `emit` returns false.
pub(crate) fn each(source: &crate::chat_source::Source, mut emit: impl FnMut(Value) -> bool) -> io::Result<u64> {
    use crate::chat_source::{agy_files, Source};
    let mut cursor = Cursor::default();
    match source {
        Source::Jsonl(path) => cursor.read_while(path, emit)?,
        Source::Agy(root) => {
            for path in agy_files(root) {
                cursor.skip_file();
                let mut more = true;
                cursor.read_while(&path, |m| {
                    more = emit(m);
                    more
                })?;
                if !more {
                    break;
                }
            }
        }
        Source::OpenCode(..) => {
            let mut more = true;
            // ponytail: the snapshot reader has no early stop; later rows are read and dropped.
            source.read_snapshot(|m| {
                if more {
                    cursor.seq += 1;
                    more = emit(wire(cursor.seq, m));
                }
            })?
        }
    }
    Ok(cursor.seq)
}

pub(crate) fn tail(source: Option<&crate::chat_source::Source>, limit: u32) -> io::Result<Value> {
    let mut messages = VecDeque::new();
    let mut model = None;
    let seq = match source {
        Some(source) => each(source, |m| {
            if m["kind"] == "model" {
                model = Some(m);
            } else if limit > 0 {
                if messages.len() == limit as usize {
                    messages.pop_front();
                }
                messages.push_back(m);
            }
            true
        })?,
        None => 0,
    };
    if let Some(model) = model {
        let at = messages.partition_point(|m| m["seq"].as_u64() < model["seq"].as_u64());
        messages.insert(at, model);
    }
    Ok(json!({"messages":messages,"seq":if messages.is_empty(){0}else{seq}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};
    #[test]
    fn model_survives_a_short_transcript_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        fs::write(&path, concat!(
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-6.2-sol\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-sonnet-4-6\",\"content\":\"Hi\"}}\n",
            "{\"type\":\"user\",\"message\":{\"content\":\"Next\"}}\n",
        )).unwrap();
        let reply = tail(Some(&crate::chat_source::Source::Jsonl(path)), 1).unwrap();
        assert_eq!(reply["messages"][0]["text"], "claude-sonnet-4-6");
        assert_eq!(reply["messages"][1]["text"], "Next");
    }

    #[test]
    fn pasted_prompts_lose_their_marker_lines() {
        let text = "\n\n<pasted_content id=\"846b\">\nFix this:\n> hi\n</pasted_content id=\"846b\">\n";
        assert_eq!(unwrap_paste(text), "Fix this:\n> hi");
        assert_eq!(unwrap_paste("a <pasted_content id=x> b"), "a <pasted_content id=x> b");
    }


    #[test]
    fn search_snippet_uses_original_characters_around_a_match() {
        let input = format!("{}İSTANBUL{}", "é".repeat(180), "ö".repeat(180));
        let got = snippet(&input, "İSTANBUL".to_lowercase().as_str()).unwrap();
        assert_eq!(got.chars().count(), 160);
        assert!(got.contains("İSTANBUL"));
        assert_eq!(snippet("AbCd", "bc").as_deref(), Some("AbCd"));
        assert_eq!(snippet("AbCd", "zx"), None);
    }

    #[test]
    fn search_reads_copilot_antigravity_and_opencode_chats() {
        use crate::chat_source::Source;
        let dir = tempfile::tempdir().unwrap();
        let copilot = dir.path().join("events.jsonl");
        fs::write(&copilot, format!("{}\n{}\n",
            json!({"type":"user.message","data":{"content":"plant a Mango tree"}}),
            json!({"type":"assistant.message","data":{"content":"done"}}))).unwrap();
        let agy = dir.path().join("agy");
        fs::create_dir(&agy).unwrap();
        fs::write(agy.join("transcript.jsonl"), format!("{}\n",
            json!({"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>mango jam</USER_REQUEST>"}))).unwrap();
        let db = dir.path().join("opencode.db");
        rusqlite::Connection::open(&db).unwrap().execute_batch(r#"
            CREATE TABLE message(id TEXT, session_id TEXT, time_created INT, data TEXT);
            CREATE TABLE part(id TEXT, message_id TEXT, data TEXT);
            INSERT INTO message VALUES ('a', 's', 1, '{"role":"user"}'), ('b', 's', 2, '{"role":"assistant"}');
            INSERT INTO part VALUES ('1', 'a', '{"type":"text","text":"hi"}'), ('2', 'b', '{"type":"text","text":"MANGO pie"}');
        "#).unwrap();
        let chats = [
            ("c".to_owned(), Source::Jsonl(copilot)),
            ("g".to_owned(), Source::Agy(agy)),
            ("o".to_owned(), Source::OpenCode(db, "s".into())),
        ];
        let hits = search(&chats, "mango", 50).unwrap();
        let got: Vec<_> = hits.iter().map(|h| (h["agent_id"].as_str().unwrap(), h["seq"].as_u64().unwrap())).collect();
        assert_eq!(got, [("c", 1), ("g", 1), ("o", 2)]);
        assert_eq!(hits[2]["snippet"], "MANGO pie");
        assert_eq!(search(&chats, "mango", 2).unwrap().len(), 2);
    }

    #[test]
    fn a_line_over_the_limit_is_skipped_without_buffering_it() {
        let path = std::env::temp_dir().join(format!("lekk-chat-long-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        writeln!(file, "{}", json!({"type":"user","message":{"content":"before"}})).unwrap();
        file.write_all(&vec![b'x'; LINE_LIMIT as usize + 10]).unwrap();
        let mut cursor = Cursor::default();
        let mut messages = Vec::new();
        cursor.read(&path, |m| messages.push(m["text"].clone())).unwrap();
        assert_eq!(messages, ["before"]);
        assert!(cursor.skipping && (cursor.partial.len() as u64) < LINE_LIMIT);
        // The long line ends in a later write; the next line reads normally.
        writeln!(file, "{}", json!({"type":"user","message":{"content":"x"}})).unwrap();
        writeln!(file, "{}", json!({"type":"user","message":{"content":"after"}})).unwrap();
        cursor.read(&path, |m| messages.push(m["text"].clone())).unwrap();
        assert_eq!(messages, ["before", "after"]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_complete_messages_once_and_returns_tail() {
        let path = std::env::temp_dir().join(format!("lekk-chat-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        for line in [
            json!({"type":"user","message":{"content":"hello"}}),
            json!({"type":"progress","message":{"content":"ignore"}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"running"},{"type":"tool_use","name":"Bash","input":{"command":"echo hello"}}]}}),
        ] {
            writeln!(file, "{line}").unwrap();
        }
        write!(file,"{}",json!({"type":"user","message":{"content":[{"type":"tool_result","content":"x".repeat(2001)}]}})).unwrap();
        let mut cursor = Cursor::default();
        let mut messages = Vec::new();
        cursor.read(&path, |m| messages.push(m)).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["text"], "hello");
        assert_eq!(messages[1]["text"], "running");
        assert_eq!(
            messages[2],
            json!({"role":"assistant","seq":3,"kind":"tool_use","tool":"Bash","text":"echo hello"})
        );
        writeln!(file).unwrap();
        messages.clear();
        cursor.read(&path, |m| messages.push(m)).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["text"], format!("{}…", "x".repeat(1999)));
        assert_eq!(
            tail(Some(&crate::chat_source::Source::Jsonl(path.clone())), 1).unwrap(),
            json!({"messages":messages,"seq":4})
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn summarizes_codex_edit_read_and_unknown_calls() {
        for (row, tool, summary) in [
            (r#"{"type":"custom_tool_call","name":"exec","input":"text(await tools.apply_patch(`*** Begin Patch\n*** Update File: crates/daemon/src/chat.rs\n*** End Patch`));"}"#, "Edit", "crates/daemon/src/chat.rs"),
            (r#"{"type":"custom_tool_call","name":"exec","input":"image((await tools.view_image({path:\"/tmp/shot.png\"})).image_url)"}"#, "Read", "/tmp/shot.png"),
            (r#"{"type":"function_call","name":"wait","arguments":"{\"cell_id\":\"abc\"}"}"#, "wait", r#"{"cell_id":"abc"}"#),
        ] {
            assert_eq!(codex_tool(&serde_json::from_str(row).unwrap()), (tool.into(), summary.into()));
        }
    }

    #[test]
    fn maps_codex_rollout_rows() {
        // Real codex 0.174 rollout rows, with long texts and ids shortened.
        let rows = [
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"01a2"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"You are Codex"}]}}"#,
            r##"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /wt"}]}}"##,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Create hello.txt containing hi"}]}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"reasoning","summary":[],"encrypted_content":"gAAA"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"I'll create it.","annotations":[]}],"phase":"commentary"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call","status":"completed","call_id":"c1","name":"exec","input":"text(await tools.exec_command({cmd:\"ls\"}));\nmore"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":[{"type":"input_text","text":"Script completed\nWall time 0.1 seconds\nOutput:\n"},{"type":"input_text","text":"{\"chunk_id\":\"d2\",\"exit_code\":0,\"output\":\"ok\\n\"}"},{"type":"input_text","text":"{\"status\":\"fulfilled\",\"value\":{\"output\":\"more\"}}"},{"type":"input_text","text":"{}"}]}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call","status":"completed","name":"exec_command","arguments":"{\"cmd\":\"printf hi > hello.txt\"}","call_id":"c2"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call_output","call_id":"c2","output":"done"}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_complete"}}"#,
        ];
        let path = std::env::temp_dir().join(format!("lekk-codex-chat-{}", std::process::id()));
        fs::write(&path, rows.join("\n") + "\n").unwrap();
        let mut messages = Vec::new();
        Cursor::default().read(&path, |m| messages.push(m)).unwrap();
        fs::remove_file(path).unwrap();
        let strip = |m: &Value| {
            (m["role"].as_str().unwrap().to_owned(), m["kind"].as_str().unwrap().to_owned(), m["tool"].as_str().map(str::to_owned), m["text"].as_str().unwrap().to_owned())
        };
        let got: Vec<_> = messages.iter().map(strip).collect();
        let want = |r: &str, k: &str, t: Option<&str>, x: &str| (r.to_owned(), k.to_owned(), t.map(str::to_owned), x.to_owned());
        assert_eq!(
            got,
            [
                want("user", "text", None, "Create hello.txt containing hi"),
                want("assistant", "text", None, "I'll create it."),
                want("assistant", "tool_use", Some("Bash"), "ls"),
                want("user", "tool_result", None, "ok\nmore"),
                want("assistant", "tool_use", Some("Bash"), "printf hi > hello.txt"),
                want("user", "tool_result", None, "done"),
            ]
        );
        assert_eq!(messages[5]["seq"], 6);
    }
}
