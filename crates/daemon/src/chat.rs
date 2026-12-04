use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::Path,
};

#[derive(Default)]
pub(crate) struct Cursor {
    offset: u64,
    seq: u64,
    partial: Vec<u8>,
}

impl Cursor {
    pub(crate) fn read(&mut self, path: &Path, mut emit: impl FnMut(Value)) -> io::Result<()> {
        let mut file = match File::open(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = std::mem::take(&mut self.partial);
        loop {
            let count = reader.read_until(b'\n', &mut line)?;
            self.offset += count as u64;
            if line.last() != Some(&b'\n') {
                if !line.is_empty() {
                    self.partial = line;
                }
                break;
            }
            let parsed = serde_json::from_slice::<Value>(&line);
            line.clear();
            let Ok(row) = parsed else {
                continue;
            };
            let Some(role @ ("assistant" | "user")) = row["type"].as_str() else {
                continue;
            };
            let mut message = |kind: &str, text: String, tool: Option<&str>| {
                self.seq += 1;
                let mut m = json!({"seq":self.seq,"role":role,"kind":kind,"text":text});
                if let Some(name) = tool {
                    m["tool"] = json!(name);
                }
                emit(m);
            };
            let content = &row["message"]["content"];
            if let Some(s) = content.as_str() {
                message("text", s.into(), None);
            }
            for block in content.as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("text") => {
                        if let Some(s) = block["text"].as_str() {
                            message("text", s.into(), None)
                        }
                    }
                    Some("tool_use") => {
                        let input = &block["input"];
                        let summary = ["command", "file_path", "path", "pattern", "query"]
                            .iter()
                            .find_map(|k| input[*k].as_str())
                            .map(str::to_owned)
                            .unwrap_or_else(|| input.to_string());
                        message(
                            "tool_use",
                            clip(summary.lines().next().unwrap_or(""), 200),
                            Some(block["name"].as_str().unwrap_or("")),
                        );
                    }
                    Some("tool_result") => {
                        let content = &block["content"];
                        let text = content.as_str().map(str::to_owned).unwrap_or_else(|| {
                            content
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|b| b["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        });
                        message("tool_result", clip(&text, 2000), None);
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

fn clip(text: &str, max: usize) -> String {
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

pub(crate) fn tail(path: Option<&Path>, limit: u32) -> io::Result<Value> {
    let mut messages = VecDeque::new();
    let mut cursor = Cursor::default();
    if let Some(path) = path {
        cursor.read(path, |m| {
            if limit > 0 {
                if messages.len() == limit as usize {
                    messages.pop_front();
                }
                messages.push_back(m);
            }
        })?;
    }
    Ok(json!({"messages":messages,"seq":if messages.is_empty(){0}else{cursor.seq}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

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
            tail(Some(&path), 1).unwrap(),
            json!({"messages":messages,"seq":4})
        );
        fs::remove_file(path).unwrap();
    }
}
