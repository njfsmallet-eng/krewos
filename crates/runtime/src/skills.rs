//! Per-agent workspace skill discovery (`<workspace_root>/<agent_id>/.agents/skills/<SKILL>/SKILL.md`),
//! prompt injection (`skill_id` and auto-discovery system hint), and `GET /api/skills`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use axum::Json;
use axum::extract::{RawQuery, State};
use axum::response::IntoResponse;
use krewos_events::{AgentState, AgentStatus, RuntimeEvent};
use krewos_web::bootstrap::ComposerSkillView;
use krewos_web::composer::is_valid_skill_slug;
use serde::Serialize;

use crate::api_state::RuntimeApiState;
use crate::ids::AgentId;
use crate::shell_exec::SHELL_EXEC_WORKSPACE_DEFAULT;

/// Public `agent.status` detail when `skill_id` is unknown or invalid for the target agent/circle.
pub const SKILL_NOT_FOUND_DETAIL: &str = "skill_not_found";

/// Maximum accepted byte size for a single `SKILL.md` file (64 KiB).
pub const MAX_SKILL_MD_BYTES: u64 = 65_536;

/// System hint header listing skills discovered in the acting agent's workspace.
pub const AVAILABLE_SKILLS_SYSTEM_PREFIX: &str = "Available workspace skills (personal to you; whenever a user request or peer message matches one of your skills and it is not already active in this prompt, you MUST first read its SKILL.md with read_file and follow its instructions and companion files before calling other tools or replying):";

/// Ingress refused: `skill_id` was sent but does not resolve to a valid workspace skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillResolveError {
    NotFound,
}

/// One validated skill discovered in `<workspace_root>/<agent_id>/.agents/skills/<id>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSkill {
    pub id: String,
    pub description: String,
    pub body: String,
    pub companion_files: Vec<String>,
}

impl DiscoveredSkill {
    /// Prompt instructions injected into `messages[0]` when this skill is explicitly invoked.
    /// Companion files (such as `reference.md`) are listed by name for progressive disclosure.
    pub fn instructions_for_agent(&self, agent_id: &str) -> String {
        if self.companion_files.is_empty() {
            return self.body.clone();
        }
        format!(
            "{}\n\nSkill directory: {}/{}/.agents/skills/{}\nCompanion files (read on demand with read_file): {}",
            self.body,
            SHELL_EXEC_WORKSPACE_DEFAULT,
            agent_id,
            self.id,
            self.companion_files.join(", ")
        )
    }
}

fn is_not_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| !meta.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_regular_dir_no_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
        .unwrap_or(false)
}

fn is_regular_file_no_symlink(path: &Path) -> Option<u64> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    Some(meta.len())
}

fn strip_optional_quotes(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].trim().to_string();
    }
    trimmed.to_string()
}

/// Parse strict `SKILL.md` YAML frontmatter (`name`, `description`) and non-empty Markdown body.
fn parse_skill_markdown(expected_slug: &str, raw: &str) -> Option<(String, String)> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }

    let mut frontmatter_lines = Vec::new();
    let mut found_closing = false;
    let mut body_offset = 0usize;

    // Locate the closing `---` line and record where the Markdown body starts.
    let after_open = text
        .strip_prefix("---\r\n")
        .or_else(|| text.strip_prefix("---\n"))?;
    let mut cursor = 0usize;
    for chunk in after_open.split_inclusive('\n') {
        let line = chunk.trim_end_matches(['\r', '\n']);
        cursor += chunk.len();
        if line.trim_end() == "---" {
            found_closing = true;
            body_offset = cursor;
            break;
        }
        frontmatter_lines.push(line);
    }
    if !found_closing {
        return None;
    }

    let body = after_open.get(body_offset..)?.trim();
    if body.is_empty() {
        return None;
    }

    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut idx = 0;
    while idx < frontmatter_lines.len() {
        let line = frontmatter_lines[idx];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        // Top-level key must not be indented.
        if line.starts_with(' ') || line.starts_with('\t') {
            return None;
        }
        let (key_raw, rest_raw) = line.split_once(':')?;
        let key = key_raw.trim();
        if key.is_empty() {
            return None;
        }
        let rest = rest_raw.trim();
        idx += 1;

        let is_folded = matches!(rest, ">" | ">-" | ">+");
        let is_literal = matches!(rest, "|" | "|-" | "|+");
        if is_folded || is_literal || rest.is_empty() {
            let mut block_lines = Vec::new();
            while idx < frontmatter_lines.len() {
                let next_line = frontmatter_lines[idx];
                if next_line.trim().is_empty() {
                    block_lines.push("");
                    idx += 1;
                    continue;
                }
                if next_line.starts_with(' ') || next_line.starts_with('\t') {
                    block_lines.push(next_line.trim());
                    idx += 1;
                } else {
                    break;
                }
            }
            let value = if is_literal {
                block_lines.join("\n").trim().to_string()
            } else {
                block_lines
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim()
                    .to_string()
            };
            fields.insert(key.to_string(), value);
        } else {
            let mut parts = vec![strip_optional_quotes(rest)];
            while idx < frontmatter_lines.len() {
                let next_line = frontmatter_lines[idx];
                if next_line.starts_with(' ') || next_line.starts_with('\t') {
                    let cont = next_line.trim();
                    if !cont.is_empty() {
                        parts.push(cont.to_string());
                    }
                    idx += 1;
                } else {
                    break;
                }
            }
            fields.insert(key.to_string(), parts.join(" ").trim().to_string());
        }
    }

    let name = fields.get("name")?.trim();
    if name != expected_slug {
        return None;
    }
    let description = fields.get("description")?.trim();
    if description.is_empty() {
        return None;
    }

    Some((description.to_string(), body.to_string()))
}

/// Extract `<slug>` when a normalized workspace-relative path targets `.agents/skills/<slug>/SKILL.md`.
pub fn skill_slug_for_workspace_rel_path(rel_path: &str) -> Option<&str> {
    let rest = rel_path.strip_prefix(".agents/skills/")?;
    let slug = rest.strip_suffix("/SKILL.md")?;
    if slug.is_empty() || slug.contains('/') {
        return None;
    }
    Some(slug)
}

/// Validate a `SKILL.md` payload for `<expected_slug>`, returning an actionable English error on failure.
pub fn validate_skill_markdown(expected_slug: &str, raw: &str) -> Result<(), String> {
    if !is_valid_skill_slug(expected_slug) {
        return Err(format!(
            "skill folder slug '{expected_slug}' must match [a-zA-Z0-9_-]{{1,64}}"
        ));
    }
    if raw.is_empty() {
        return Err("SKILL.md cannot be empty".to_string());
    }
    if raw.len() as u64 > MAX_SKILL_MD_BYTES {
        return Err(format!(
            "SKILL.md exceeds the {MAX_SKILL_MD_BYTES} byte limit"
        ));
    }
    if parse_skill_markdown(expected_slug, raw).is_none() {
        return Err(format!(
            "invalid SKILL.md format for '/{expected_slug}': must start with YAML frontmatter ('---\\nname: {expected_slug}\\ndescription: <non-empty summary>\\n---') where `name` equals '{expected_slug}', followed by a non-empty Markdown body"
        ));
    }
    Ok(())
}

/// If `rel_path` targets `.agents/skills/<slug>/SKILL.md`, enforce [`validate_skill_markdown`].
pub fn validate_workspace_skill_write(rel_path: &str, content: &str) -> Result<(), String> {
    if let Some(slug) = skill_slug_for_workspace_rel_path(rel_path) {
        validate_skill_markdown(slug, content)?;
    }
    Ok(())
}

fn read_skill_md_bounded(path: &Path) -> Option<String> {
    use std::io::Read;

    #[cfg(unix)]
    let open_res = {
        use nix::libc;
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    };
    #[cfg(not(unix))]
    let open_res = fs::File::open(path);

    let file = open_res.ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_SKILL_MD_BYTES {
        return None;
    }
    let mut raw = String::new();
    let read_bytes = file
        .take(MAX_SKILL_MD_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if read_bytes == 0 || (read_bytes as u64) > MAX_SKILL_MD_BYTES {
        return None;
    }
    Some(raw)
}

fn load_single_skill_dir(skill_dir: &Path, slug: &str) -> Option<DiscoveredSkill> {
    if !is_valid_skill_slug(slug) || !is_regular_dir_no_symlink(skill_dir) {
        return None;
    }
    let skill_md_path = skill_dir.join("SKILL.md");
    let size = is_regular_file_no_symlink(&skill_md_path)?;
    if size == 0 || size > MAX_SKILL_MD_BYTES {
        return None;
    }
    let raw = read_skill_md_bounded(&skill_md_path)?;
    let (description, body) = parse_skill_markdown(slug, &raw)?;

    let mut companion_files = Vec::new();
    if let Ok(entries) = fs::read_dir(skill_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name == "SKILL.md" || name.starts_with('.') {
                continue;
            }
            if name
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\')
            {
                continue;
            }
            let path = entry.path();
            if is_regular_file_no_symlink(&path).is_some() {
                companion_files.push(name.to_string());
            }
        }
    }
    companion_files.sort();

    Some(DiscoveredSkill {
        id: slug.to_string(),
        description,
        body,
        companion_files,
    })
}

/// Discover all valid skills in `<workspace_root>/<agent_id>/.agents/skills/`, sorted by `id`.
pub fn discover_agent_skills(workspace_root: &Path, agent_id: &str) -> Vec<DiscoveredSkill> {
    let Some(valid_agent) = AgentId::parse(agent_id) else {
        return Vec::new();
    };
    let agent_root = workspace_root.join(valid_agent.as_str());
    let dot_agents = agent_root.join(".agents");
    let skills_root = dot_agents.join("skills");
    if !is_not_symlink(&agent_root)
        || !is_regular_dir_no_symlink(&dot_agents)
        || !is_regular_dir_no_symlink(&skills_root)
    {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&skills_root) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(slug) = file_name.to_str() else {
            continue;
        };
        if let Some(skill) = load_single_skill_dir(&entry.path(), slug) {
            skills.push(skill);
        }
    }
    skills.sort_by(|a, b| a.id.cmp(&b.id));
    skills
}

/// Discover one specific skill in `<workspace_root>/<agent_id>/.agents/skills/<skill_id>/`.
pub fn discover_agent_skill(
    workspace_root: &Path,
    agent_id: &str,
    skill_id: &str,
) -> Option<DiscoveredSkill> {
    let valid_agent = AgentId::parse(agent_id)?;
    let slug = skill_id.trim();
    if !is_valid_skill_slug(slug) {
        return None;
    }
    let agent_root = workspace_root.join(valid_agent.as_str());
    let dot_agents = agent_root.join(".agents");
    let skills_root = dot_agents.join("skills");
    if !is_not_symlink(&agent_root)
        || !is_regular_dir_no_symlink(&dot_agents)
        || !is_regular_dir_no_symlink(&skills_root)
    {
        return None;
    }
    load_single_skill_dir(&skills_root.join(slug), slug)
}

/// Instruction text for an agent's workspace skill id, if present and valid.
pub fn skill_instructions_for_agent(
    workspace_root: &Path,
    agent_id: &str,
    skill_id: &str,
) -> Option<String> {
    discover_agent_skill(workspace_root, agent_id, skill_id)
        .map(|skill| skill.instructions_for_agent(agent_id.trim()))
}

/// Resolve `skill_id` for a 1:1 agent turn (`Some` -> must exist in that agent's workspace).
pub fn resolve_skill_for_agent_post_turn(
    workspace_root: &Path,
    agent_id: &str,
    skill_id: Option<&String>,
) -> Result<Option<String>, SkillResolveError> {
    match skill_id {
        None => Ok(None),
        Some(id) => skill_instructions_for_agent(workspace_root, agent_id, id)
            .map(Some)
            .ok_or(SkillResolveError::NotFound),
    }
}

/// Validate `skill_id` for a group (circle) turn: accepted when at least one member of the circle
/// owns the skill in their workspace. Returns the canonical skill slug so each waking member can
/// load its own workspace copy.
pub fn resolve_skill_for_group_post_turn(
    workspace_root: &Path,
    member_ids: &[String],
    skill_id: Option<&String>,
) -> Result<Option<String>, SkillResolveError> {
    let Some(raw) = skill_id else {
        return Ok(None);
    };
    let slug = raw.trim();
    if !is_valid_skill_slug(slug) {
        return Err(SkillResolveError::NotFound);
    }
    let any_member_owns = member_ids
        .iter()
        .any(|member_id| discover_agent_skill(workspace_root, member_id, slug).is_some());
    if any_member_owns {
        Ok(Some(slug.to_string()))
    } else {
        Err(SkillResolveError::NotFound)
    }
}

/// Build the auto-discovery system hint listing skills in `<workspace_root>/<agent_id>/.agents/skills/`
/// that are not already injected as `active_skill_id` on this turn.
pub fn available_skills_system_hint(
    workspace_root: &Path,
    agent_id: &str,
    active_skill_id: Option<&str>,
) -> Option<String> {
    let active = active_skill_id.map(str::trim).filter(|s| !s.is_empty());
    let skills: Vec<DiscoveredSkill> = discover_agent_skills(workspace_root, agent_id)
        .into_iter()
        .filter(|skill| Some(skill.id.as_str()) != active)
        .collect();
    if skills.is_empty() {
        return None;
    }
    let agent_trimmed = agent_id.trim();
    let lines: Vec<String> = skills
        .into_iter()
        .map(|skill| {
            let path = format!(
                "{}/{}/.agents/skills/{}/SKILL.md",
                SHELL_EXEC_WORKSPACE_DEFAULT, agent_trimmed, skill.id
            );
            if skill.companion_files.is_empty() {
                format!("- /{}: {} (path: {})", skill.id, skill.description, path)
            } else {
                format!(
                    "- /{}: {} (path: {}; companion files: {})",
                    skill.id,
                    skill.description,
                    path,
                    skill.companion_files.join(", ")
                )
            }
        })
        .collect();
    Some(format!(
        "{}\n{}",
        AVAILABLE_SKILLS_SYSTEM_PREFIX,
        lines.join("\n")
    ))
}

/// Composer autocomplete view for a single agent (`Intimate` view).
pub fn discover_agent_composer_skills(
    workspace_root: &Path,
    agent_id: &str,
) -> Vec<ComposerSkillView> {
    discover_agent_skills(workspace_root, agent_id)
        .into_iter()
        .map(|skill| ComposerSkillView {
            id: skill.id,
            description: skill.description,
            member_names: Vec::new(),
        })
        .collect()
}

/// Composer autocomplete view for a circle (`Circle` view): union of member skills sorted by `id`,
/// with owning members' display names attached.
pub fn discover_circle_composer_skills(
    workspace_root: &Path,
    members: &[(String, String)],
) -> Vec<ComposerSkillView> {
    let mut by_id: BTreeMap<String, ComposerSkillView> = BTreeMap::new();
    for (member_id, display_name) in members {
        for skill in discover_agent_skills(workspace_root, member_id) {
            let entry = by_id
                .entry(skill.id.clone())
                .or_insert_with(|| ComposerSkillView {
                    id: skill.id,
                    description: skill.description,
                    member_names: Vec::new(),
                });
            if !display_name.trim().is_empty() && !entry.member_names.contains(display_name) {
                entry.member_names.push(display_name.clone());
            }
        }
    }
    by_id.into_values().collect()
}

/// Fail-closed bus outcome for unknown / empty skill (`agent.status` only — no new discriminant).
pub fn skill_not_found_agent_status() -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Error,
        detail: SKILL_NOT_FOUND_DETAIL.into(),
        ..Default::default()
    })
}

#[derive(Debug, Serialize)]
struct GetSkillsResponse {
    skills: Vec<ComposerSkillView>,
}

/// `GET /api/skills?agent=<id>` or `GET /api/skills?circle=<thread_id>` — live skill discovery for the `/` menu.
pub async fn get_skills(
    State(state): State<RuntimeApiState>,
    RawQuery(raw_query): RawQuery,
) -> impl IntoResponse {
    let mut agent: Option<String> = None;
    let mut circle: Option<String> = None;
    if let Some(raw) = raw_query.as_deref() {
        for (key, value) in form_urlencoded::parse(raw.as_bytes()) {
            let trimmed = value.trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            match key.as_ref() {
                "agent" => agent = Some(trimmed),
                "circle" => circle = Some(trimmed),
                _ => {}
            }
        }
    }

    let workspace_root = state.workspace_root().to_path_buf();
    let skills = if let Some(circle_id) = circle {
        if state.has_sqlite_store() {
            let members = state
                .call_store(move |store| {
                    let member_ids = store.list_thread_members(&circle_id).unwrap_or_default();
                    let mut pairs = Vec::with_capacity(member_ids.len());
                    for member_id in member_ids {
                        if let Ok(agent_row) = store.get_agent(&member_id) {
                            pairs.push((agent_row.id, agent_row.name));
                        }
                    }
                    Ok(pairs)
                })
                .await
                .unwrap_or_default();
            tokio::task::spawn_blocking(move || {
                discover_circle_composer_skills(&workspace_root, &members)
            })
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        }
    } else if let Some(agent_id) = agent {
        let valid_agent = if state.has_sqlite_store() {
            let check_id = agent_id.clone();
            state
                .call_store(move |store| Ok(store.get_agent(&check_id).is_ok()))
                .await
                .unwrap_or(false)
        } else {
            true
        };
        if valid_agent {
            tokio::task::spawn_blocking(move || {
                discover_agent_composer_skills(&workspace_root, &agent_id)
            })
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Json(GetSkillsResponse { skills })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_workspace(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "krewos-skills-unit-{label}-{}-{}",
            std::process::id(),
            crate::attachments::new_attachment_id().expect("id")
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("workspace dir");
        dir
    }

    fn write_skill_file(
        workspace: &Path,
        agent_id: &str,
        slug: &str,
        content: &str,
    ) -> std::path::PathBuf {
        let dir = workspace
            .join(agent_id)
            .join(".agents")
            .join("skills")
            .join(slug);
        fs::create_dir_all(&dir).expect("skill dir");
        let md = dir.join("SKILL.md");
        fs::write(&md, content).expect("write SKILL.md");
        dir
    }

    #[test]
    fn discovers_valid_skills_with_multiline_frontmatter_and_companion_files() {
        let ws = temp_workspace("valid");
        let dir = write_skill_file(
            &ws,
            "bob",
            "deploy-check",
            "---\nname: deploy-check\ndescription: >-\n  Verify deployment readiness\n  inside an agent workspace.\n---\n\n# Deploy Check\n\nRun the checklist.\n",
        );
        fs::write(dir.join("reference.md"), "# Reference\nDetails").expect("companion");
        fs::write(dir.join(".hidden"), "ignored").expect("hidden");

        let skills = discover_agent_skills(&ws, "bob");
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].id, "deploy-check");
        assert_eq!(
            skills[0].description,
            "Verify deployment readiness inside an agent workspace."
        );
        assert_eq!(skills[0].body, "# Deploy Check\n\nRun the checklist.");
        assert_eq!(skills[0].companion_files, vec!["reference.md".to_string()]);

        let instructions =
            skill_instructions_for_agent(&ws, "bob", "deploy-check").expect("instructions");
        assert!(instructions.starts_with("# Deploy Check\n\nRun the checklist."));
        assert!(
            instructions.contains("Skill directory: /workspace/bob/.agents/skills/deploy-check")
        );
        assert!(
            instructions.contains("Companion files (read on demand with read_file): reference.md")
        );
        assert!(!instructions.contains("shell_exec"));
        assert!(AVAILABLE_SKILLS_SYSTEM_PREFIX.contains("read_file"));
        assert!(!AVAILABLE_SKILLS_SYSTEM_PREFIX.contains("shell_exec"));
    }

    #[test]
    fn rejects_invalid_frontmatter_name_mismatch_empty_body_and_oversized_files() {
        let ws = temp_workspace("invalid");
        // Missing frontmatter
        write_skill_file(&ws, "bob", "no-fm", "# Just markdown\n");
        // Mismatched name vs folder
        write_skill_file(
            &ws,
            "bob",
            "wrong-folder",
            "---\nname: other-name\ndescription: Valid desc\n---\nBody\n",
        );
        // Empty description
        write_skill_file(
            &ws,
            "bob",
            "empty-desc",
            "---\nname: empty-desc\ndescription:   \n---\nBody\n",
        );
        // Empty body
        write_skill_file(
            &ws,
            "bob",
            "empty-body",
            "---\nname: empty-body\ndescription: Desc\n---\n   \n",
        );
        // Oversized (> 64 KiB)
        let huge = format!(
            "---\nname: huge\ndescription: Desc\n---\n{}",
            "x".repeat(70_000)
        );
        write_skill_file(&ws, "bob", "huge", &huge);

        assert!(discover_agent_skills(&ws, "bob").is_empty());
    }

    #[test]
    fn circle_skills_aggregate_member_names_and_auto_discovery_hint_omits_active_skill() {
        let ws = temp_workspace("circle");
        write_skill_file(
            &ws,
            "bob",
            "deploy",
            "---\nname: deploy\ndescription: Deploy app\n---\nRun deploy.\n",
        );
        let dir = write_skill_file(
            &ws,
            "bob",
            "audit",
            "---\nname: audit\ndescription: Security audit\n---\nRun audit.\n",
        );
        fs::write(dir.join("reference.md"), "ref").expect("ref");
        write_skill_file(
            &ws,
            "ada",
            "deploy",
            "---\nname: deploy\ndescription: Deploy app\n---\nAda deploy.\n",
        );

        let circle = discover_circle_composer_skills(
            &ws,
            &[
                ("bob".to_string(), "Bob".to_string()),
                ("ada".to_string(), "Ada".to_string()),
            ],
        );
        assert_eq!(circle.len(), 2);
        assert_eq!(circle[0].id, "audit");
        assert_eq!(circle[0].member_names, vec!["Bob".to_string()]);
        assert_eq!(circle[1].id, "deploy");
        assert_eq!(
            circle[1].member_names,
            vec!["Bob".to_string(), "Ada".to_string()]
        );

        // When `deploy` is active in messages[0], the auto-discovery hint only lists `audit`.
        let hint = available_skills_system_hint(&ws, "bob", Some("deploy")).expect("hint");
        assert!(hint.contains("- /audit: Security audit (path: /workspace/bob/.agents/skills/audit/SKILL.md; companion files: reference.md)"));
        assert!(!hint.contains("/deploy:"));

        // For Ada, who only has `deploy`, when `deploy` is active there is no extra hint.
        assert!(available_skills_system_hint(&ws, "ada", Some("deploy")).is_none());
    }

    #[test]
    fn validate_workspace_skill_write_enforces_slug_frontmatter_and_body() {
        assert_eq!(
            skill_slug_for_workspace_rel_path(".agents/skills/my-skill/SKILL.md"),
            Some("my-skill")
        );
        assert_eq!(
            skill_slug_for_workspace_rel_path(".agents/skills/my-skill/nested/SKILL.md"),
            None
        );
        assert_eq!(skill_slug_for_workspace_rel_path("notes/SKILL.md"), None);

        // Non-skill files bypass skill validation.
        assert!(validate_workspace_skill_write("notes/todo.md", "# Todo").is_ok());

        // Valid skill succeeds.
        assert!(
            validate_workspace_skill_write(
                ".agents/skills/audit_1/SKILL.md",
                "---\nname: audit_1\ndescription: Security checklist\n---\n\nRun checks.\n",
            )
            .is_ok()
        );

        // Invalid folder slug fails.
        let bad_slug =
            validate_workspace_skill_write(".agents/skills/bad.slug/SKILL.md", "---\n---\nBody");
        assert!(bad_slug.is_err());

        // Mismatched `name` in frontmatter fails with actionable hint.
        let mismatch = validate_workspace_skill_write(
            ".agents/skills/audit/SKILL.md",
            "---\nname: other\ndescription: Security checklist\n---\nBody\n",
        )
        .expect_err("mismatch must fail");
        assert!(mismatch.contains("name: audit"));
    }
}
