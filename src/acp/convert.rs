//! Conversions between the protocol's types (`agent-client-protocol-schema`) and the core's
//! (`core::agent::protocol`), so that the protocol stays in the service (design §26).

use agent_client_protocol_schema::v1 as acp;

use crate::core::agent::protocol::{
    AgentCommandInfo, AuthMethod, PermissionKind, PermissionOption, PlanEntry, PlanStatus,
    PromptBlock, SessionUpdate, ToolCall, ToolCallPatch, ToolContent, ToolKind, ToolStatus,
};
use crate::core::location::EnvPath;
use crate::core::lsp::uri::path_to_uri;

/// The text of a content block, for a message: text as it is, other kinds named.
pub(super) fn block_text(block: &acp::ContentBlock) -> String {
    match block {
        acp::ContentBlock::Text(text) => text.text.clone(),
        acp::ContentBlock::ResourceLink(link) => format!("[{}]({})", link.name, link.uri),
        acp::ContentBlock::Resource(resource) => match &resource.resource {
            acp::EmbeddedResourceResource::TextResourceContents(text) => {
                format!("[resource]({})", text.uri)
            }
            acp::EmbeddedResourceResource::BlobResourceContents(blob) => {
                format!("[resource]({})", blob.uri)
            }
            _ => "[resource]".to_string(),
        },
        acp::ContentBlock::Image(_) => "[image]".to_string(),
        acp::ContentBlock::Audio(_) => "[audio]".to_string(),
        _ => "[content]".to_string(),
    }
}

fn tool_kind(kind: acp::ToolKind) -> ToolKind {
    match kind {
        acp::ToolKind::Read => ToolKind::Read,
        acp::ToolKind::Edit => ToolKind::Edit,
        acp::ToolKind::Delete => ToolKind::Delete,
        acp::ToolKind::Move => ToolKind::Move,
        acp::ToolKind::Search => ToolKind::Search,
        acp::ToolKind::Execute => ToolKind::Execute,
        acp::ToolKind::Think => ToolKind::Think,
        acp::ToolKind::Fetch => ToolKind::Fetch,
        acp::ToolKind::SwitchMode => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn tool_status(status: acp::ToolCallStatus) -> ToolStatus {
    match status {
        acp::ToolCallStatus::Pending => ToolStatus::Pending,
        acp::ToolCallStatus::InProgress => ToolStatus::InProgress,
        acp::ToolCallStatus::Completed => ToolStatus::Completed,
        acp::ToolCallStatus::Failed => ToolStatus::Failed,
        _ => ToolStatus::Pending,
    }
}

/// How many lines a change adds and removes, counted cheaply: lines of the new text not in
/// the old, and the other way round, as multisets.
fn line_counts(old: &str, new: &str) -> (usize, usize) {
    use std::collections::HashMap;
    let mut counts: HashMap<&str, isize> = HashMap::new();
    for line in old.lines() {
        *counts.entry(line).or_default() -= 1;
    }
    for line in new.lines() {
        *counts.entry(line).or_default() += 1;
    }
    let added = counts
        .values()
        .filter(|&&n| n > 0)
        .map(|&n| n.unsigned_abs())
        .sum();
    let removed = counts
        .values()
        .filter(|&&n| n < 0)
        .map(|&n| n.unsigned_abs())
        .sum();
    (added, removed)
}

fn tool_content(content: &acp::ToolCallContent) -> ToolContent {
    match content {
        acp::ToolCallContent::Content(content) => ToolContent::Text(block_text(&content.content)),
        acp::ToolCallContent::Diff(diff) => {
            let (added, removed) =
                line_counts(diff.old_text.as_deref().unwrap_or(""), &diff.new_text);
            ToolContent::Diff {
                path: diff.path.display().to_string(),
                added,
                removed,
            }
        }
        acp::ToolCallContent::Terminal(terminal) => {
            ToolContent::Terminal(terminal.terminal_id.0.to_string())
        }
        _ => ToolContent::Text(String::new()),
    }
}

fn location(location: &acp::ToolCallLocation) -> String {
    match location.line {
        Some(line) => format!("{}:{line}", location.path.display()),
        None => location.path.display().to_string(),
    }
}

/// A tool call, as the core keeps it.
pub(super) fn tool_call(call: &acp::ToolCall) -> ToolCall {
    ToolCall {
        id: call.tool_call_id.0.to_string(),
        title: call.title.clone(),
        kind: tool_kind(call.kind),
        status: tool_status(call.status),
        locations: call.locations.iter().map(location).collect(),
        content: call.content.iter().map(tool_content).collect(),
    }
}

/// A change to a tool call, as the core keeps it.
pub(super) fn tool_patch(update: &acp::ToolCallUpdate) -> ToolCallPatch {
    let fields = &update.fields;
    ToolCallPatch {
        id: update.tool_call_id.0.to_string(),
        title: fields.title.clone(),
        kind: fields.kind.map(tool_kind),
        status: fields.status.map(tool_status),
        locations: fields
            .locations
            .as_ref()
            .map(|l| l.iter().map(location).collect()),
        content: fields
            .content
            .as_ref()
            .map(|c| c.iter().map(tool_content).collect()),
    }
}

/// A session update, as the core keeps it; `None` for updates the core does not show.
pub(super) fn session_update(update: &acp::SessionUpdate) -> Option<SessionUpdate> {
    Some(match update {
        acp::SessionUpdate::UserMessageChunk(chunk) => {
            SessionUpdate::UserText(block_text(&chunk.content))
        }
        acp::SessionUpdate::AgentMessageChunk(chunk) => {
            SessionUpdate::AgentText(block_text(&chunk.content))
        }
        acp::SessionUpdate::AgentThoughtChunk(chunk) => {
            SessionUpdate::Thought(block_text(&chunk.content))
        }
        acp::SessionUpdate::ToolCall(call) => SessionUpdate::ToolCall(tool_call(call)),
        acp::SessionUpdate::ToolCallUpdate(update) => {
            SessionUpdate::ToolCallUpdate(tool_patch(update))
        }
        acp::SessionUpdate::Plan(plan) => SessionUpdate::Plan(
            plan.entries
                .iter()
                .map(|entry| PlanEntry {
                    content: entry.content.clone(),
                    status: match entry.status {
                        acp::PlanEntryStatus::InProgress => PlanStatus::InProgress,
                        acp::PlanEntryStatus::Completed => PlanStatus::Completed,
                        _ => PlanStatus::Pending,
                    },
                })
                .collect(),
        ),
        acp::SessionUpdate::CurrentModeUpdate(mode) => {
            SessionUpdate::Mode(mode.current_mode_id.0.to_string())
        }
        acp::SessionUpdate::AvailableCommandsUpdate(commands) => SessionUpdate::Commands(
            commands
                .available_commands
                .iter()
                .map(|c| AgentCommandInfo {
                    name: c.name.clone(),
                    description: c.description.clone(),
                })
                .collect(),
        ),
        _ => return None,
    })
}

/// The options of a permission request, as the core keeps them.
pub(super) fn permission_options(options: &[acp::PermissionOption]) -> Vec<PermissionOption> {
    options
        .iter()
        .map(|o| PermissionOption {
            id: o.option_id.0.to_string(),
            name: o.name.clone(),
            kind: match o.kind {
                acp::PermissionOptionKind::AllowOnce => PermissionKind::AllowOnce,
                acp::PermissionOptionKind::AllowAlways => PermissionKind::AllowAlways,
                acp::PermissionOptionKind::RejectAlways => PermissionKind::RejectAlways,
                // An unknown kind is treated as the safest.
                _ => PermissionKind::RejectOnce,
            },
        })
        .collect()
}

/// The ways to sign in, as the core keeps them.
pub(super) fn auth_methods(methods: &[acp::AuthMethod]) -> Vec<AuthMethod> {
    methods
        .iter()
        .filter_map(|method| match method {
            acp::AuthMethod::Agent(m) => Some(AuthMethod {
                id: m.id.0.to_string(),
                name: m.name.clone(),
                description: m.description.clone(),
                terminal_args: None,
                terminal_env: Vec::new(),
            }),
            acp::AuthMethod::Terminal(m) => {
                let mut env: Vec<(String, String)> =
                    m.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                env.sort();
                Some(AuthMethod {
                    id: m.id.0.to_string(),
                    name: m.name.clone(),
                    description: m.description.clone(),
                    terminal_args: Some(m.args.clone()),
                    terminal_env: env,
                })
            }
            _ => None,
        })
        .collect()
}

/// The URI of a file, for a resource.
fn uri(path: &EnvPath) -> String {
    path_to_uri(path).map_or_else(|| format!("file://{path}"), |u| u.as_str().to_string())
}

/// The blocks of a prompt. An agent that takes no embedded resources gets their text as text,
/// after a link to the file.
pub(super) fn prompt(blocks: &[PromptBlock], embedded: bool) -> Vec<acp::ContentBlock> {
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            PromptBlock::Text(text) => {
                out.push(acp::ContentBlock::Text(acp::TextContent::new(text.clone())));
            }
            PromptBlock::Link { path, name } => {
                out.push(acp::ContentBlock::ResourceLink(acp::ResourceLink::new(
                    name.clone(),
                    uri(path),
                )));
            }
            PromptBlock::Resource { path, lines, text } => {
                let mut uri = uri(path);
                if let Some((first, last)) = lines {
                    uri.push_str(&format!("#L{first}-L{last}"));
                }
                if embedded {
                    let contents = acp::TextResourceContents::new(text.clone(), uri);
                    out.push(acp::ContentBlock::Resource(acp::EmbeddedResource::new(
                        acp::EmbeddedResourceResource::TextResourceContents(contents),
                    )));
                } else {
                    let fence = crate::core::agent::transcript::fence_for(text);
                    out.push(acp::ContentBlock::Text(acp::TextContent::new(format!(
                        "{uri}\n{fence}\n{}\n{fence}",
                        text.trim_end_matches('\n')
                    ))));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_counts_count_lines_added_and_removed() {
        assert_eq!(line_counts("a\nb\nc\n", "a\nx\nc\ny\n"), (2, 1));
        assert_eq!(line_counts("", "a\n"), (1, 0));
    }

    #[test]
    fn resources_go_as_text_to_agents_without_embedded_context() {
        let path = EnvPath::new("/p/a.rs").expect("a path");
        let blocks = [PromptBlock::Resource {
            path,
            lines: Some((2, 3)),
            text: "x\n```\n".into(),
        }];
        let sent = prompt(&blocks, false);
        let acp::ContentBlock::Text(text) = &sent[0] else {
            panic!("text");
        };
        assert_eq!(text.text, "file:///p/a.rs#L2-L3\n````\nx\n```\n````");
        assert!(matches!(
            prompt(&blocks, true)[0],
            acp::ContentBlock::Resource(_)
        ));
    }

    #[test]
    fn a_resource_sent_as_text_cannot_end_its_block_after_a_carriage_return() {
        // Review M8 M-5: the fence was sized by runs at the starts of lines only.
        let blocks = [PromptBlock::Resource {
            path: EnvPath::new("/p/a.rs").expect("a path"),
            lines: None,
            text: "x\r````\ny".into(),
        }];
        let sent = prompt(&blocks, false);
        let acp::ContentBlock::Text(text) = &sent[0] else {
            panic!("text");
        };
        assert_eq!(text.text, "file:///p/a.rs\n`````\nx\r````\ny\n`````");
    }
}
