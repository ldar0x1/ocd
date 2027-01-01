//! Skills (`core/skill.ts`, `core/plugin/skill.ts`, `core/config/plugin/skill.ts`, compatibility roots).

use std::path::PathBuf;

use indexmap::IndexMap;
use oc_config::sources::{Skill, SkillSource};

use crate::location::Location;

const OPENCODE_CONTENT: &str = include_str!("../../../assets/skill/opencode.md");
/// What the skill says about the server's API from Code Mode, put before its `## [Client]` section (2.7.0, #76688).
const OPENCODE_API_CONTENT: &str = include_str!("../../../assets/skill/opencode-api.md");
const REPORT_CONTENT: &str = include_str!("../../../assets/skill/report.md");
/// `BrowserSkill.info.content` (plugin-browser/src/skill.ts), its operation list included.
const BROWSER_CONTENT: &str = include_str!("../../../assets/skill/browser.md");
const BROWSER_DESCRIPTION: &str = "Use the in-app browser: open and read pages, click and fill forms, take screenshots, check console and network logs, and profile performance and memory. Load it before your first browser tool call.";
pub const OPENCODE_DESCRIPTION: &str = "Use this skill for any question about OpenCode itself, including how OpenCode works, using or configuring it, migrating from V1 to V2, troubleshooting it, developing plugins or integrations, using the OpenCode SDK, clients, server, or API, and contributing to the OpenCode codebase. Also use it for OpenCode agents, commands, skills, tools, permissions, MCP servers, providers, models, themes, keybinds, formatters, the CLI, TUI, desktop app, and web app.";
const REPORT_DESCRIPTION: &str = "Use when the user wants to report an opencode issue or bug. Collect standard diagnostics, add user-specific reproduction context, and publish the issue with GitHub CLI.";

macro_rules! skill_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../../../assets/skill/opencode/", $path)))),*]
    };
}

/// `skill://opencode/api.md` and the pages it points to (`plugin/skill/opencode/api.ts`, 2.7.0 #76688), in its order.
const OPENCODE_API_FILES: &[(&str, &str)] = skill_files![
    "api.md",
    "api/agent.md",
    "api/automation.md",
    "api/blob.md",
    "api/command.md",
    "api/form.md",
    "api/generate/decisions.md",
    "api/generate/image.md",
    "api/generate/speech.md",
    "api/generate/text.md",
    "api/generate/transcription.md",
    "api/generate/video.md",
    "api/info.md",
    "api/job.md",
    "api/location.md",
    "api/mcp.md",
    "api/model.md",
    "api/permission.md",
    "api/plugin.md",
    "api/project.md",
    "api/provider.md",
    "api/reference.md",
    "api/session/index.md",
    "api/session/active.md",
    "api/session/agent.md",
    "api/session/command.md",
    "api/session/compact.md",
    "api/session/context.md",
    "api/session/diff.md",
    "api/session/fork.md",
    "api/session/form.md",
    "api/session/generate.md",
    "api/session/inbox.md",
    "api/session/interrupt.md",
    "api/session/message.md",
    "api/session/model.md",
    "api/session/permission.md",
    "api/session/prompt.md",
    "api/session/synthetic.md",
    "api/session/wait.md",
    "api/skill.md",
    "api/usage.md",
    "api/vcs.md",
    "api/worktree.md",
];

fn os_type() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        "windows" => "Windows_NT",
        other => other,
    }
}

fn os_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn report_content(version: &str, channel: &str, plugins: &[String]) -> String {
    let terminal = ["TERM_PROGRAM", "TERM", "COLORTERM"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| format!("{k}={v}")))
        .collect::<Vec<_>>()
        .join(", ");
    let terminal = if terminal.is_empty() { "Unavailable: terminal environment variables are not set".to_string() } else { terminal };
    let shell = std::env::var("SHELL")
        .or_else(|_| std::env::var("ComSpec"))
        .or_else(|_| std::env::var("COMSPEC"))
        .unwrap_or_else(|_| "Unavailable: shell environment variable is not set".into());
    let mut sorted = plugins.to_vec();
    sorted.sort();
    [
        REPORT_CONTENT.to_string(),
        String::new(),
        "## Runtime Diagnostics Snapshot".into(),
        String::new(),
        "These values were captured when the built-in report skill was registered. Verify them before publishing.".into(),
        String::new(),
        format!("- opencode version: {version}"),
        format!("- install/channel: {channel}"),
        format!(
            "- OS: {} {} ({} {}{})",
            os_type(),
            os_release(),
            crate::instructions::js_platform(),
            arch(),
            if emulated_on_arm64() { ", emulated on ARM64" } else { "" }
        ),
        format!("- Terminal: {terminal}"),
        format!("- Shell: {shell}"),
        format!("- Active plugins: {}", if sorted.is_empty() { "None found in config".to_string() } else { sorted.join(", ") }),
        // 2.4.3 (#66290): `Global.Path.log`.
        format!("- Log directory: {}", oc_util::Global::resolve().log.display()),
    ]
    .join("\n")
}

/// All skills for a location, later sources replacing earlier ones by id (without plugins; see
/// `Plugins::skills`).
pub async fn list(location: &Location, global: &oc_util::Global, version: &str) -> Vec<Skill> {
    with_configured(builtin(location, version), location, global).await
}

/// The built-in skills (`opencode.skill`, a `pre` internal plugin).
pub fn builtin(location: &Location, version: &str) -> Vec<Skill> {
    builtin_with(version, &configured_plugins(location), describes_api(&location.entries))
}

/// Whether the OpenCode skill describes `opencode://`: not where the config denies all of `execute`, which would call
/// it, or all of `opencode_api`.
pub fn describes_api(entries: &[oc_config::Entry]) -> bool {
    let rules: Vec<oc_schema::types::PermissionRule> = entries
        .iter()
        .filter_map(|entry| match entry {
            oc_config::Entry::Document { info, .. } => info.permissions.clone(),
            _ => None,
        })
        .flatten()
        .collect();
    !oc_tools::policy::is_action_denied("execute", &rules) && !oc_tools::policy::is_action_denied("opencode_api", &rules)
}

/// The configured plugin targets the report skill lists (`configuredPlugins`).
pub fn configured_plugins(location: &Location) -> Vec<String> {
    oc_config::fold::plugins(&location.entries)
        .iter()
        .map(|p| serde_json::to_value(p).ok().and_then(|v| v.as_str().map(str::to_string).or_else(|| v["package"].as_str().map(str::to_string))).unwrap_or_default())
        .collect()
}

/// The built-in skills with the report skill's diagnostics captured for `plugins`: upstream captures them when
/// the `opencode.skill` plugin registers the skill (its activation), not on every read.
/// `api`: the OpenCode skill describes the server's API from Code Mode ([`describes_api`]), with its files.
pub fn builtin_with(version: &str, plugins: &[String], api: bool) -> Vec<Skill> {
    let opencode = match api {
        true => OPENCODE_CONTENT.replacen("## [Client]", &format!("{OPENCODE_API_CONTENT}\n## [Client]"), 1),
        false => OPENCODE_CONTENT.to_string(),
    };
    let files: Vec<(String, String)> = if api {
        OPENCODE_API_FILES.iter().map(|(path, content)| (path.to_string(), content.to_string())).collect()
    } else {
        Vec::new()
    };
    let mut out: Vec<Skill> = Vec::new();
    for (id, name, description, path, content, files) in [
        ("opencode", "OpenCode", OPENCODE_DESCRIPTION, "skill://opencode/SKILL.md", opencode, files),
        ("report", "Report", REPORT_DESCRIPTION, "skill://report/SKILL.md", report_content(version, oc_util::version::CHANNEL, plugins), Vec::new()),
    ] {
        out.push(Skill { id: id.into(), name: name.into(), description: Some(description.into()), autoinvoke: None, path: PathBuf::from(path), content, files, origin: None });
    }
    out
}

/// The built-in `browser` skill that the `opencode.browser` plugin adds (plugin-browser/src/skill.ts).
/// Every agent denies it until a desktop browser attaches, so the model never sees it in the CLI.
pub fn browser() -> Skill {
    Skill {
        id: "browser".into(),
        name: "Browser".into(),
        description: Some(BROWSER_DESCRIPTION.into()),
        autoinvoke: None,
        path: PathBuf::from("skill://browser/SKILL.md"),
        content: BROWSER_CONTENT.trim_end_matches('\n').to_string(),
        files: Vec::new(),
        origin: None,
    }
}

/// Adds `skill` like the skill editor's `add` (a `Map.set`): an existing id is replaced in place.
pub fn add(skills: &mut Vec<Skill>, skill: Skill) {
    match skills.iter_mut().find(|s| s.id == skill.id) {
        Some(existing) => *existing = skill,
        None => skills.push(skill),
    }
}

/// Applies the compatibility roots and configured skill sources (`post` internal plugins) after
/// `skills`, later ids replacing earlier ones.
pub async fn with_configured(skills: Vec<Skill>, location: &Location, global: &oc_util::Global) -> Vec<Skill> {
    with_sources(skills, location, global, true, true).await
}

/// [`with_configured`] with the compatibility roots (`opencode.config.compatibility`) and the
/// configured sources (`opencode.config.skill`) individually enabled.
pub async fn with_sources(skills: Vec<Skill>, location: &Location, global: &oc_util::Global, compat: bool, config: bool) -> Vec<Skill> {
    let home = &global.home;
    let mut out: IndexMap<String, Skill> = IndexMap::new();
    for s in skills {
        out.insert(s.id.clone(), s);
    }
    // Compatibility roots register before config sources, so configured skills win (`plugin/internal.ts`).
    let (claude, agents) = location.sources.compatibility();
    for s in oc_config::sources::compatibility_skills(&claude, &agents).into_iter().filter(|_| compat) {
        out.insert(s.id.clone(), s);
    }
    let sources = if config { oc_config::sources::skill_sources(&location.entries, home, &location.directory) } else { vec![] };
    for source in sources {
        let dirs = match source {
            SkillSource::Directory { path } => vec![path],
            SkillSource::Url { url } => crate::skill_discovery::pull_cached(&global.cache, &url).await,
        };
        for path in dirs {
            let Ok(dir) = oc_util::fs::canonicalize(&path) else { continue };
            for s in oc_config::sources::scan_skills(&dir) {
                out.insert(s.id.clone(), s);
            }
        }
    }
    out.into_values().collect()
}

/// Under emulation on Windows ARM64, `os.arch()` reads x64 but `PROCESSOR_IDENTIFIER` still names the
/// ARM host.
fn emulated_on_arm64() -> bool {
    cfg!(windows) && arch() == "x64" && std::env::var("PROCESSOR_IDENTIFIER").is_ok_and(|p| p.starts_with("ARM"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opencode(api: bool) -> Skill {
        builtin_with("1.2.3", &[], api).into_iter().find(|skill| skill.id == "opencode").unwrap()
    }

    /// skill.test.ts (2.7.0, #76688) "advertises opencode:// fetch in the opencode skill on the server's own
    /// environment" and "leaves opencode:// fetch out ...".
    #[test]
    fn the_opencode_skill_describes_the_api_where_scripts_have_it() {
        let skill = opencode(true);
        let (before, after) = skill.content.split_once("## [API]").unwrap();
        assert!(!before.contains("opencode://") && after.contains("Read `skill://opencode/api.md`"));
        assert!(after.contains("`Content-Type: application/json`.\n\n## [Client]"));
        let plain = opencode(false);
        assert_eq!(plain.content, OPENCODE_CONTENT);
        assert!(!plain.content.contains("opencode://") && plain.files.is_empty());
    }

    /// Every page the index names is there, every other page is named, and the index has the routes the list has.
    #[test]
    fn the_skills_files_are_the_ones_its_index_names() {
        let files = opencode(true).files;
        assert_eq!(files.len(), 44);
        let index = &files[0];
        assert_eq!(index.0, "api.md");
        for (path, _) in &files[1..] {
            assert!(index.1.contains(&format!("## {path}")) || index.1.contains(path.as_str()), "{path}");
        }
    }

    #[test]
    fn a_config_that_denies_the_api_leaves_it_out() {
        let describes = |text: serde_json::Value| {
            let info = oc_config::Info::from_value(&text).unwrap();
            describes_api(&[oc_config::Entry::Document { path: None, info, integration: None, wellknown: None }])
        };
        use serde_json::json;
        let rule = |action: &str, resource: &str, effect: &str| json!({ "action": action, "resource": resource, "effect": effect });
        assert!(describes(json!({})));
        for action in ["opencode_api", "execute", "*"] {
            assert!(!describes(json!({ "permissions": [rule(action, "*", "deny")] })), "{action}");
        }
        assert!(describes(json!({ "permissions": [rule("opencode_api", "POST *", "deny")] })));
        assert!(describes(json!({ "permissions": [rule("opencode_api", "*", "deny"), rule("opencode_api", "GET *", "allow")] })));
        assert!(describes(json!({ "permissions": [rule("opencode_api", "*", "ask")] })));
    }
}
