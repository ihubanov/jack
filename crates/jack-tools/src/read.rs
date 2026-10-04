//! The `Read` tool (issue #39).
//!
//! Schema and the semantics below are the **observed** ones
//! (`conformance/fixtures/tools/tools.json`; `docs/spec/tools/tool-set.md` §2): up to 2000
//! lines from the start by default, optional `offset`/`limit`, `cat -n`-style numbered
//! output with line numbers starting at 1; a missing path is an error, a directory is an
//! error. The structured `data` mirrors the observed `toolUseResult` shape
//! (`{type:"text", file:{filePath, content, numLines, startLine, totalLines}}`, jack-spec #46).
//!
//! ## Not yet pinned (see `docs/spec/tools/read-glob.md`, jack-spec #46)
//!
//! The exact byte output (the appended `<system-reminder>`), image/PDF/notebook handling, and
//! a literal definition of `offset` (0- vs 1-based) await the behavior spec; this implements
//! the observed description and the shape above.

use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// Default cap on lines returned (observed description: "reads up to 2000 lines").
const DEFAULT_LIMIT: usize = 2000;

/// The `Read` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct Read;

impl Read {
    /// A new `Read` tool (stateless).
    #[must_use]
    pub fn new() -> Self {
        Read
    }
}

#[async_trait]
impl Tool for Read {
    fn name(&self) -> &str {
        "Read"
    }

    fn description(&self) -> &str {
        "Reads a file from the local filesystem. Returns `cat -n`-style numbered lines \
         (line number + tab); defaults to up to 2000 lines from the start, with optional \
         offset/limit. file_path must be absolute."
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["file_path"],
            "properties": {
                "file_path": { "type": "string", "description": "The absolute path to the file to read" },
                "limit": { "type": "integer", "exclusiveMinimum": 0, "maximum": 9007199254740991_u64,
                           "description": "The number of lines to read. Only provide if the file is too large to read at once." },
                "offset": { "type": "integer", "minimum": 0, "maximum": 9007199254740991_u64,
                            "description": "The line number to start reading from. Only provide if the file is too large to read at once" },
                "pages": { "type": "string",
                           "description": "Page range for PDF files (e.g., \"1-5\", \"3\", \"10-20\"). Only applicable to PDF files. Maximum 20 pages per request." }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(file_path) = input.get("file_path").and_then(Value::as_str) else {
            return Outcome::error("Read: missing required `file_path`");
        };
        let path = PathBuf::from(file_path);
        if !path.is_absolute() {
            return Outcome::error(format!("Read: file_path must be absolute: {file_path}"));
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Outcome::error(format!("Read: file not found: {file_path}"));
            }
            Err(err) => return Outcome::error(format!("Read: {file_path}: {err}")),
        };

        // Line numbers cover every `\n`-split segment, including the trailing empty one (the
        // observed capture numbers a 4-line file to line 5). `offset` is the 1-based first
        // line to return (0 or absent → line 1); `limit` caps the count.
        let segments: Vec<&str> = content.split('\n').collect();
        let total_lines = segments.len();
        let start = input
            .get("offset")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .max(1) as usize;
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .map(|l| l as usize)
            .unwrap_or(DEFAULT_LIMIT);

        let first = start.saturating_sub(1);
        let numbered = segments
            .iter()
            .enumerate()
            .skip(first)
            .take(limit)
            .map(|(i, line)| format!("{}\t{line}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        let num_lines = segments.len().saturating_sub(first).min(limit);

        Outcome::Ok {
            content: numbered.clone(),
            data: Some(json!({
                "type": "text",
                "file": {
                    "filePath": file_path,
                    "content": numbered,
                    "numLines": num_lines,
                    "startLine": start,
                    "totalLines": total_lines,
                }
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "read-test".into(),
        }
    }

    fn temp_file(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("jack-read-{}-{name}", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        path
    }

    #[tokio::test]
    async fn numbers_lines_cat_n_style() {
        let path = temp_file("numbered", "alpha\nbravo\n");
        let out = Read
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx())
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(content, "1\talpha\n2\tbravo\n3\t");
                let file = &data.unwrap()["file"];
                assert_eq!(file["totalLines"], 3);
                assert_eq!(file["startLine"], 1);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn offset_and_limit_select_a_window() {
        let path = temp_file("window", "l1\nl2\nl3\nl4\n");
        let out = Read
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 2, "limit": 2 }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => assert_eq!(content, "2\tl2\n3\tl3"),
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_file_is_an_error() {
        let out = Read
            .call(json!({ "file_path": "/no/such/jack-file" }), &ctx())
            .await;
        assert!(matches!(out, Outcome::Error { .. }));
    }

    #[tokio::test]
    async fn relative_path_is_rejected() {
        let out = Read.call(json!({ "file_path": "rel.txt" }), &ctx()).await;
        assert!(matches!(out, Outcome::Error { .. }));
    }

    #[test]
    fn schema_requires_an_absolute_file_path() {
        let schema = Read.schema();
        assert_eq!(schema["required"][0], "file_path");
        assert_eq!(schema["additionalProperties"], false);
    }
}
