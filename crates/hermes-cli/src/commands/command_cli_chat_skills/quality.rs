{
            println!("Skill quality scorecard");
            println!("======================\n");
            if !tokio::fs::try_exists(&skills_dir).await.unwrap_or(false) {
                println!("No skills installed.");
                return Ok(());
            }

            const MAX_SKILL_SCAN_FILE_BYTES: usize = 2 * 1024 * 1024;

            static WEAK_QUALITY_REGEX: std::sync::LazyLock<Option<Regex>> =
                std::sync::LazyLock::new(|| {
                    Regex::new(r"(?i)\b(todo|fixme|placeholder|stub)\b").ok()
                });
            static RISKY_QUALITY_REGEX: std::sync::LazyLock<Option<Regex>> =
                std::sync::LazyLock::new(|| {
                    Regex::new(r"(?i)\b(rm\s+-rf|mkfs|dd\s+if=|eval\s*\(|exec\s*\()").ok()
                });

            #[derive(Debug)]
            struct SkillQualityRow {
                name: String,
                score: i32,
                tier: &'static str,
                notes: Vec<String>,
            }

            enum QualityDocRead {
                Text(String),
                Missing,
                Symlink,
                Oversized,
                InvalidUtf8,
            }

            fn quality_entry_is_link(meta: &std::fs::Metadata) -> bool {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    let attrs = meta.file_attributes();
                    meta.file_type().is_symlink() || (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                }
                #[cfg(not(windows))]
                {
                    meta.file_type().is_symlink()
                }
            }

            async fn open_quality_regular_file(
                doc_path: &Path,
            ) -> std::io::Result<tokio::fs::File> {
                let mut open_opts = tokio::fs::OpenOptions::new();
                open_opts.read(true);
                #[cfg(unix)]
                open_opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
                #[cfg(windows)]
                open_opts.custom_flags(
                    windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                );
                let handle = open_opts.open(doc_path).await?;
                let opened_meta = handle.metadata().await?;
                let safe_file = (!quality_entry_is_link(&opened_meta) && opened_meta.is_file())
                    .then_some(handle)
                    .ok_or(std::io::ErrorKind::InvalidInput)?;
                Ok(safe_file)
            }

            async fn read_skill_doc_bounded(doc_path: &Path) -> std::io::Result<QualityDocRead> {
                use tokio::io::AsyncReadExt;
                let Ok(sym) = tokio::fs::symlink_metadata(doc_path).await else {
                    return Ok(QualityDocRead::Missing);
                };
                if quality_entry_is_link(&sym) {
                    return Ok(QualityDocRead::Symlink);
                }
                let safe_file = open_quality_regular_file(doc_path).await?;
                let mut raw = Vec::new();
                let cap = (MAX_SKILL_SCAN_FILE_BYTES + 1) as u64;
                safe_file.take(cap).read_to_end(&mut raw).await?;
                if raw.len() > MAX_SKILL_SCAN_FILE_BYTES {
                    return Ok(QualityDocRead::Oversized);
                }
                Ok(match String::from_utf8(raw) {
                    Ok(doc) => QualityDocRead::Text(doc),
                    Err(_) => QualityDocRead::InvalidUtf8,
                })
            }

            fn quality_tier_for_score(score: i32) -> &'static str {
                if score >= 85 {
                    "excellent"
                } else if score >= 70 {
                    "good"
                } else if score >= 55 {
                    "watch"
                } else {
                    "fallback"
                }
            }

            fn score_skill_markdown(content: &str) -> (i32, Vec<String>) {
                let mut score = 100i32;
                let mut notes = Vec::new();
                let (frontmatter, _) = hermes_tools::tools::skill_utils::parse_frontmatter(content);
                for required in ["name", "version", "description", "category"] {
                    if frontmatter.get(required).and_then(|v| v.as_str()).is_none() {
                        score -= 8;
                        notes.push(format!("missing_frontmatter:{}", required));
                    }
                }
                let line_count = content.lines().count();
                if line_count < 20 {
                    score -= 10;
                    notes.push("short_skill_doc".to_string());
                } else if line_count > 80 {
                    score += 4;
                }
                if WEAK_QUALITY_REGEX
                    .as_ref()
                    .is_some_and(|re| re.is_match(content))
                {
                    score -= 8;
                    notes.push("contains_placeholder_markers".to_string());
                }
                if RISKY_QUALITY_REGEX
                    .as_ref()
                    .is_some_and(|re| re.is_match(content))
                {
                    score -= 20;
                    notes.push("contains_risky_exec_pattern".to_string());
                }
                (score, notes)
            }

            async fn apply_skill_layout_bonuses(
                skill_dir: &Path,
                score: &mut i32,
                notes: &mut Vec<String>,
            ) {
                if tokio::fs::try_exists(skill_dir.join("scripts"))
                    .await
                    .unwrap_or(false)
                {
                    *score += 6;
                } else {
                    *score -= 4;
                    notes.push("no_scripts".to_string());
                }
                if tokio::fs::try_exists(skill_dir.join("examples"))
                    .await
                    .unwrap_or(false)
                {
                    *score += 4;
                } else {
                    notes.push("no_examples".to_string());
                }
                if tokio::fs::try_exists(skill_dir.join("templates"))
                    .await
                    .unwrap_or(false)
                {
                    *score += 3;
                }
                if tokio::fs::try_exists(skill_dir.join("tests"))
                    .await
                    .unwrap_or(false)
                {
                    *score += 4;
                }
            }

            let mut rows: Vec<SkillQualityRow> = Vec::new();

            if let Ok(mut entries) = tokio::fs::read_dir(&skills_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if let Ok(dir_meta) = tokio::fs::symlink_metadata(&path).await {
                        if quality_entry_is_link(&dir_meta) {
                            println!("Skipping '{}': symlink skill directory (not followed)", name);
                            continue;
                        }
                        if !dir_meta.is_dir() {
                            continue;
                        }
                        let skill_md = path.join("SKILL.md");
                        let content = match read_skill_doc_bounded(&skill_md)
                            .await
                            .unwrap_or(QualityDocRead::Missing)
                        {
                            QualityDocRead::Text(text) => text,
                            QualityDocRead::Missing => continue,
                            QualityDocRead::Symlink => {
                                println!(
                                    "Skipping '{}': SKILL.md is a symlink (not followed)",
                                    name
                                );
                                continue;
                            }
                            QualityDocRead::Oversized => {
                                println!("Skipping '{}': SKILL.md exceeds 2 MiB limit", name);
                                continue;
                            }
                            QualityDocRead::InvalidUtf8 => {
                                println!("Skipping '{}': SKILL.md is not valid UTF-8", name);
                                continue;
                            }
                        };

                        let (mut score, mut notes) = score_skill_markdown(&content);
                        apply_skill_layout_bonuses(&path, &mut score, &mut notes).await;
                        score = score.clamp(0, 100);
                        let tier = quality_tier_for_score(score);
                        rows.push(SkillQualityRow {
                            name,
                            score,
                            tier,
                            notes,
                        });
                    }
                }
            }

            if rows.is_empty() {
                println!("No skills installed.");
                return Ok(());
            }
            rows.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)));
            println!("{:28} {:>5} {:>10}  notes", "skill", "score", "tier");
            println!("{}", "-".repeat(84));
            for row in &rows {
                let notes = if row.notes.is_empty() {
                    "-".to_string()
                } else {
                    row.notes.join(",")
                };
                println!(
                    "{:28} {:>5} {:>10}  {}",
                    row.name, row.score, row.tier, notes
                );
            }

            let fallback: Vec<&SkillQualityRow> =
                rows.iter().filter(|row| row.score < 55).collect();
            if !fallback.is_empty() {
                println!("\nFallback recommendations:");
                for row in fallback {
                    println!(
                        "- {}: run `hermes skills update --apply` or reinstall from a trusted registry source.",
                        row.name
                    );
                }
            } else {
                println!("\nFallback recommendations: none (all tracked skills >= watch tier).");
            }
        }
