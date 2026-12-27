//! The skills layer: markdown playbooks under `/skills` in the shell VFS
//! (D-027), indexed into the per-turn system prompt so the model knows
//! they exist and how to read/write them.
//!
//! A skill is just a markdown file with optional YAML-ish frontmatter
//! (`name` / `description`). The index is rebuilt from the VFS on every
//! turn, so user edits and deletions take effect immediately; seeding is
//! best-effort and only happens on a fresh filesystem. Caps keep the
//! prompt small: at most 24 entries and 4000 chars for the whole section.

use super::vfs::Vfs;

/// The directory skills live in (absolute, VFS-relative).
pub const SKILLS_DIR: &str = "/skills";

/// How many skills the index lists at most.
const MAX_INDEX_ENTRIES: usize = 24;
/// The whole section is capped at this many chars (never mid-line).
const MAX_INDEX_CHARS: usize = 4000;
/// Descriptions are cut at this many chars, with "..." appended.
const MAX_DESCRIPTION_CHARS: usize = 200;

/// One skill: its display name and a one-line description.
pub struct Skill {
    pub name: String,
    pub description: String,
}

/// Parse the frontmatter block of a skill file into `(name, description)`.
///
/// The file must start with a `---` line; `key: value` lines follow until
/// the closing `---` line. Only `name` and `description` are recognized
/// (keys are case-insensitive, values trimmed, one layer of matching
/// surrounding quotes stripped); unknown keys are ignored. No block, an
/// unclosed block, or an empty value yields `None` for that field. Values
/// never span lines.
pub fn parse_frontmatter(content: &str) -> (Option<String>, Option<String>) {
    let mut lines = content.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    for line in lines {
        let line = line.trim();
        if line == "---" {
            return (name, description);
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = unquote(value.trim());
        if value.is_empty() {
            continue;
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            _ => {}
        }
    }
    // Ran out of lines without a closing `---`: malformed, ignore it all.
    (None, None)
}

/// Strip one layer of matching surrounding quotes, if present.
fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return value[1..value.len() - 1].to_owned();
        }
    }
    value.to_owned()
}

/// Cut `s` to at most `max` chars, appending "..." when something was cut.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("...");
    out
}

/// Collect the skills under `/skills`: `.md` files only, sorted by name,
/// capped at [`MAX_INDEX_ENTRIES`]. A missing or non-directory `/skills`
/// yields an empty list.
fn collect_skills(vfs: &Vfs) -> Vec<Skill> {
    let Ok(entries) = vfs.list(SKILLS_DIR) else {
        return Vec::new();
    };
    let mut names: Vec<&str> = entries
        .iter()
        .filter(|e| !e.is_dir && e.name.ends_with(".md"))
        .map(|e| e.name.as_str())
        .collect();
    names.sort();
    let mut skills = Vec::new();
    for name in names {
        if skills.len() >= MAX_INDEX_ENTRIES {
            break;
        }
        let Ok(content) = vfs.read(&format!("{SKILLS_DIR}/{name}")) else { continue };
        let (fm_name, fm_description) = parse_frontmatter(&content);
        let stem = name.strip_suffix(".md").unwrap_or(name);
        skills.push(Skill {
            // Empty frontmatter values count as absent (see parse_frontmatter).
            name: fm_name.unwrap_or_else(|| stem.to_owned()),
            description: truncate(&fm_description.unwrap_or_default(), MAX_DESCRIPTION_CHARS),
        });
    }
    skills
}

/// The `## Skills` section appended to the per-turn system prompt.
///
/// With no `.md` files under `/skills` (or no `/skills` at all) it explains
/// that skills do not exist yet and how to create one. Otherwise it lists
/// `- name: description` lines (description omitted when empty), capped at
/// 24 entries and 4000 chars for the whole section — entries are never
/// added partially.
pub fn index_section(vfs: &Vfs) -> String {
    let skills = collect_skills(vfs);
    let mut out = String::from("\n\n## Skills\n");
    if skills.is_empty() {
        out.push_str(
            "No skills exist yet. Skills are markdown playbooks under /skills in the \
             shell filesystem; create one with `write skills/<name>.md` and read one \
             back with `cat skills/<name>.md`.\n",
        );
        return out;
    }
    out.push_str(
        "Markdown playbooks live in /skills in the shell filesystem: read one with \
         `cat skills/<file>`, write one with `write skills/<file>`.\n\
         Available skills:\n",
    );
    for skill in &skills {
        let line = if skill.description.is_empty() {
            format!("- {}\n", skill.name)
        } else {
            format!("- {}: {}\n", skill.name, skill.description)
        };
        if out.chars().count() + line.chars().count() > MAX_INDEX_CHARS {
            break;
        }
        out.push_str(&line);
    }
    out
}

/// The starter playbook written on a fresh filesystem.
const SEEDED_WEB_FETCH: &str = "---\n\
name: web-fetch\n\
description: How to fetch web pages and APIs with the web_fetch tool, including its CORS limits\n\
---\n\
\n\
Use the `web_fetch` tool for anything the page shell cannot fetch directly. The \
request runs on the host page, so it inherits the host page's CORS policy and \
cookies. The tool returns JSON with `status`, `content_type`, and `text` fields. \
For large responses, save the text into the VFS with `write` so later commands \
can process it.\n";

/// Seed the starter skill if `/skills` does not exist as a directory yet.
///
/// Idempotent by design: an existing `/skills` (even an empty one, or one
/// the user emptied) is left alone, so deletions and edits stick. Write
/// errors are ignored — seeding is best effort.
pub fn seed_if_fresh(vfs: &mut Vfs) {
    // `list` only succeeds for directories, which is exactly the check we
    // want (a stray `/skills` *file* must not be clobbered).
    if vfs.list(SKILLS_DIR).is_ok() {
        return;
    }
    let _ = vfs.write(&format!("{SKILLS_DIR}/web-fetch.md"), SEEDED_WEB_FETCH);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_parses_name_and_description() {
        let content = "---\nname: my skill\ndescription: does a thing\n---\n\nBody.\n";
        let (name, description) = parse_frontmatter(content);
        assert_eq!(name.as_deref(), Some("my skill"));
        assert_eq!(description.as_deref(), Some("does a thing"));
    }

    #[test]
    fn frontmatter_absent_yields_none() {
        let (name, description) = parse_frontmatter("# Just a heading\n\nBody.\n");
        assert_eq!(name, None);
        assert_eq!(description, None);
        assert_eq!(parse_frontmatter(""), (None, None));
    }

    #[test]
    fn frontmatter_unclosed_block_is_malformed() {
        let content = "---\nname: never closed\ndescription: also lost\n";
        assert_eq!(parse_frontmatter(content), (None, None));
    }

    #[test]
    fn frontmatter_strips_one_layer_of_quotes() {
        let content = "---\nname: \"quoted\"\ndescription: 'single'\nother: \"keeps inner \"quotes\"\"\n---\n";
        let (name, description) = parse_frontmatter(content);
        assert_eq!(name.as_deref(), Some("quoted"));
        assert_eq!(description.as_deref(), Some("single"));
    }

    #[test]
    fn frontmatter_keys_are_case_insensitive_and_unknown_keys_ignored() {
        let content = "---\nNAME: upper\nDescription: mixed case\nauthor: someone\n---\n";
        let (name, description) = parse_frontmatter(content);
        assert_eq!(name.as_deref(), Some("upper"));
        assert_eq!(description.as_deref(), Some("mixed case"));
    }

    #[test]
    fn index_lists_skills_sorted_with_stem_fallback_and_truncation() {
        let mut vfs = Vfs::new();
        // No frontmatter: name falls back to the file stem, no description.
        vfs.write("/skills/zeta.md", "# Zeta\n").unwrap();
        // Frontmatter wins; long description gets cut at 200 chars + "...".
        let long = "x".repeat(300);
        vfs
            .write(
                "/skills/alpha.md",
                &format!("---\nname: Alpha\ndescription: {long}\n---\nBody.\n"),
            )
            .unwrap();
        // Non-.md files and directories are ignored.
        vfs.write("/skills/notes.txt", "nope").unwrap();
        vfs.mkdir("/skills/subdir", false).unwrap();

        let section = index_section(&vfs);
        assert!(section.starts_with("\n\n## Skills\n"), "{section:?}");
        assert!(section.contains("Available skills:"), "{section:?}");
        let alpha = format!("- Alpha: {}...", "x".repeat(MAX_DESCRIPTION_CHARS));
        let zeta_pos = section.find("- zeta\n").expect("zeta line");
        let alpha_pos = section.find(&alpha).expect("alpha line");
        assert!(alpha_pos < zeta_pos, "sorted by name, not frontmatter order");
        assert!(!section.contains(&"x".repeat(MAX_DESCRIPTION_CHARS + 1)), "description must be truncated");
        assert!(!section.contains("notes.txt") && !section.contains("subdir"), "{section:?}");
    }

    #[test]
    fn index_empty_case_explains_how_to_create_skills() {
        let vfs = Vfs::new();
        let section = index_section(&vfs);
        assert!(section.starts_with("\n\n## Skills\n"), "{section:?}");
        assert!(section.contains("No skills exist yet"), "{section:?}");
        assert!(section.contains("write skills/<name>.md"), "{section:?}");
        assert!(section.contains("cat skills/<name>.md"), "{section:?}");
    }

    #[test]
    fn index_caps_at_24_entries() {
        let mut vfs = Vfs::new();
        for i in 0..25 {
            vfs.write(&format!("/skills/skill-{i:02}.md"), &format!("---\nname: s{i}\n---\n")).unwrap();
        }
        let section = index_section(&vfs);
        let lines = section.lines().filter(|l| l.starts_with("- ")).count();
        assert_eq!(lines, MAX_INDEX_ENTRIES, "25 files must cap at {MAX_INDEX_ENTRIES} entries");
        assert!(section.contains("- s23"), "first 24 kept");
        assert!(!section.contains("- s24"), "25th dropped");
    }

    #[test]
    fn seed_creates_web_fetch_and_is_idempotent() {
        let mut vfs = Vfs::new();
        seed_if_fresh(&mut vfs);
        assert!(vfs.exists("/skills/web-fetch.md"));
        let seeded = vfs.read("/skills/web-fetch.md").unwrap();
        let (name, description) = parse_frontmatter(&seeded);
        assert_eq!(name.as_deref(), Some("web-fetch"));
        assert!(description.unwrap().contains("web_fetch tool"));

        // Editing sticks; seeding again does not resurrect or overwrite.
        vfs.write("/skills/web-fetch.md", "user edit").unwrap();
        seed_if_fresh(&mut vfs);
        assert_eq!(vfs.read("/skills/web-fetch.md").unwrap(), "user edit");

        // An existing but emptied /skills directory is respected too.
        let mut vfs2 = Vfs::new();
        vfs2.mkdir(SKILLS_DIR, true).unwrap();
        seed_if_fresh(&mut vfs2);
        assert!(vfs2.list(SKILLS_DIR).unwrap().is_empty());
    }
}
