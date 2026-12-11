//! **P-16 — `# MCP Server Instructions`.**
//!
//! Present **only when a CONNECTED MCP server supplied instructions** at its handshake; each such
//! server's instructions are injected under a `## <server name>` sub-heading, introduced by the
//! pinned `# MCP Server Instructions` heading (`docs/HARNESS_AGENT_PROMPTS.md` §2.12).
//!
//! ## The trap this section exists to avoid
//!
//! The list is **CONNECTED** servers, **not configured** ones. A server whose handshake failed — a
//! server the user wrote into config but that is not reachable this session — must **not** be
//! advertised to the model as available. Advertising a dead server tells the model it can call
//! tools that do not exist, which is the "worse than absent, because it tells the model something
//! untrue" failure the plumbing rules name. So the fact this section reads is populated from the
//! **connection result**, never from a config re-read: a failed server simply never enters
//! [`Facts::mcp_servers`].
//!
//! **Dynamic** — the connected set is per-session.

use super::Facts;

/// Render the MCP-instructions section, or empty when no connected server supplied instructions.
#[must_use]
pub fn render(f: &Facts) -> String {
    let with_instructions: Vec<_> = f
        .mcp_servers
        .iter()
        .filter(|s| !s.instructions.trim().is_empty())
        .collect();
    if with_instructions.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "# MCP Server Instructions\n\n\
         These connected MCP servers supplied instructions for using their tools and resources:\n",
    );
    for server in with_instructions {
        let name = &server.name;
        let instructions = server.instructions.trim_end();
        out.push_str(&format!("\n## {name}\n\n{instructions}\n"));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::{Facts, McpInstructions};

    #[test]
    fn absent_when_no_connected_server_supplied_instructions() {
        assert_eq!(render(&Facts::default()), "");
        // A connected server that supplied NO instructions does not create the section.
        let silent = Facts {
            mcp_servers: vec![McpInstructions {
                name: "quiet".into(),
                instructions: "  ".into(),
            }],
            ..Default::default()
        };
        assert_eq!(render(&silent), "");
    }

    #[test]
    fn present_with_one_sub_heading_per_connected_server() {
        let facts = Facts {
            mcp_servers: vec![
                McpInstructions {
                    name: "sage".into(),
                    instructions: "Prefer sage_backlog over guessing.".into(),
                },
                McpInstructions {
                    name: "explorer".into(),
                    instructions: "Cite file paths and line numbers.".into(),
                },
            ],
            ..Default::default()
        };
        let got = render(&facts);
        assert!(got.starts_with("# MCP Server Instructions\n"), "got: {got}");
        assert!(got.contains("## sage\n\nPrefer sage_backlog over guessing."));
        assert!(got.contains("## explorer\n\nCite file paths and line numbers."));
    }
}
