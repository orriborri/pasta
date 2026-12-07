use std::fs;
use std::path::Path;

/// Append low-confidence discoveries to today's daily note for user review.
///
/// A daily note that cannot be read or written is logged and left as it was.
///
/// # Errors
/// Returns the `journal` role's error when today's daily note has no folder.
pub fn surface_discoveries(
    vault: &pasta_common::vault::Vault,
    discoveries: &[Discovery],
) -> Result<(), pasta_common::vault::RoleError> {
    if discoveries.is_empty() {
        return Ok(());
    }

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let path = vault.daily_note(&today)?;

    let section = format_discoveries(discoveries);

    if path.exists() {
        // An unreadable note is left alone: writing would replace it with just this section.
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "cannot read the daily note for KB discoveries");
                return Ok(());
            }
        };
        if content.contains("## KB Discoveries") {
            // Already has section — replace it
            let before = content
                .split("## KB Discoveries")
                .next()
                .unwrap_or(&content);
            let after = content
                .split("## KB Discoveries")
                .nth(1)
                .and_then(|s| s.find("\n## ").map(|pos| &s[pos..]))
                .unwrap_or("");
            write_or_warn(&path, &format!("{before}{section}{after}"));
        } else {
            // Append section
            write_or_warn(&path, &format!("{content}\n{section}"));
        }
    }
    // Don't create a daily note if it doesn't exist — that's the daily-writer's job
    Ok(())
}

fn write_or_warn(path: &Path, text: &str) {
    if let Err(e) = fs::write(path, text) {
        tracing::warn!(path = %path.display(), error = %e, "cannot write KB discoveries to the daily note");
    }
}

fn format_discoveries(discoveries: &[Discovery]) -> String {
    use std::fmt::Write;
    let mut out = String::from(
        "## KB Discoveries\n\nNew contacts/links found during sync — review and confirm:\n\n",
    );
    // Writing into a String cannot fail, so the results are dropped.
    for d in discoveries {
        match d {
            Discovery::NewPerson {
                name,
                source,
                identifier,
            } => {
                let _ = writeln!(
                    out,
                    "- [ ] **New person**: {name} (via {source}, id: `{identifier}`)"
                );
            }
            Discovery::NewIdentifier { person, key, value } => {
                let _ = writeln!(out, "- [ ] **New ID for {person}**: {key} = `{value}`");
            }
        }
    }
    out.push('\n');
    out
}

/// A discovery surfaced for user review.
#[derive(Debug, Clone)]
pub enum Discovery {
    NewPerson {
        name: String,
        source: String,
        identifier: String,
    },
    NewIdentifier {
        person: String,
        key: String,
        value: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discoveries_leave_an_unreadable_daily_note_untouched() {
        let root =
            std::env::temp_dir().join(format!("kb-pipeline-discoveries-{}", std::process::id()));
        let journal = root.join("00-09 System/00 Management/00.03 Journal");
        fs::create_dir_all(&journal).unwrap();
        fs::write(
            root.join(pasta_common::vault::REGISTRY_FILE),
            r#"{"entries":[{"jd_id":"00.03","label":"Journal","state":"management","role":"journal"}]}"#,
        )
        .unwrap();
        let vault = pasta_common::vault::Vault::new(&root);
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let note = vault.daily_note(&today).unwrap();
        // Not UTF-8, so it cannot be read as text.
        let bytes = b"# Today\n\xff\xfe notes\n".to_vec();
        fs::write(&note, &bytes).unwrap();

        let found = [Discovery::NewPerson {
            name: "Ada".to_string(),
            source: "gitlab".to_string(),
            identifier: "ada".to_string(),
        }];
        surface_discoveries(&vault, &found).unwrap();

        assert_eq!(fs::read(&note).unwrap(), bytes);
        let _ = fs::remove_dir_all(&root);
    }
}
