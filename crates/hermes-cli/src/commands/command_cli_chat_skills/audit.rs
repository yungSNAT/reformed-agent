{
            println!("Security audit of installed skills");
            println!("==================================\n");
            if !tokio::fs::try_exists(&skills_dir).await.unwrap_or(false) {
                println!("No skills installed.");
                return Ok(());
            }

            const MAX_SKILL_SCAN_FILE_BYTES: usize = 2 * 1024 * 1024;

            struct AuditFinding {
                file: String,
                pattern: String,
                severity: &'static str, // "warning" or "critical"
            }

            struct CompiledAuditRule {
                regex: Option<Regex>,
                description: &'static str,
                severity: &'static str,
            }

            static AUDIT_RULES: std::sync::LazyLock<Vec<CompiledAuditRule>> =
                std::sync::LazyLock::new(|| {
                    const SPECS: &[(&str, &str, &str)] = &[
                        // Shell injection (critical)
                        (
                            r"(?i)\b(rm\s+-rf|mkfs|dd\s+if=)",
                            "Shell command injection (destructive command)",
                            "critical",
                        ),
                        (
                            r"(?i)(:\(\)\{.*;\}|fork\s+bomb)",
                            "Fork bomb pattern",
                            "critical",
                        ),
                        (
                            r"(?i)\b(sudo\s+|su\s+-\s)",
                            "Privilege escalation attempt",
                            "critical",
                        ),
                        (
                            r"(?i)(export\s+PATH|PATH\s*=\s*/)",
                            "PATH environment manipulation",
                            "critical",
                        ),
                        (
                            r"(?i)chmod\s+[0-7]*777",
                            "Overly permissive file permissions",
                            "critical",
                        ),
                        (
                            r"(?i)\beval\s*\(",
                            "Dynamic code evaluation (eval)",
                            "critical",
                        ),
                        (
                            r"(?i)\bexec\s*\(",
                            "Dynamic code execution (exec)",
                            "critical",
                        ),
                        (
                            r"(?i)(os\.system|subprocess\.call|subprocess\.run|subprocess\.Popen)",
                            "Subprocess execution",
                            "critical",
                        ),
                        // Path traversal (critical)
                        (r"\.\.[\\/]", "Path traversal (../)", "critical"),
                        // Internal network URLs (warning)
                        (
                            r"(?i)://127\.0\.0\.1",
                            "Internal network URL (127.0.0.1)",
                            "warning",
                        ),
                        (
                            r"(?i)://localhost",
                            "Internal network URL (localhost)",
                            "warning",
                        ),
                        (
                            r"(?i)://10\.\d+\.\d+\.\d+",
                            "Internal network URL (10.x.x.x)",
                            "warning",
                        ),
                        (
                            r"(?i)://192\.168\.\d+\.\d+",
                            "Internal network URL (192.168.x.x)",
                            "warning",
                        ),
                        (
                            r"(?i)://0\.0\.0\.0",
                            "Internal network URL (0.0.0.0)",
                            "warning",
                        ),
                        (r"(?i)://\[::1\]", "Internal network URL (::1)", "warning"),
                        // Credential patterns (critical)
                        (
                            r#"(?i)(password\s*=\s*['"][^'"]{3,}['"])"#,
                            "Hardcoded password",
                            "critical",
                        ),
                        (
                            r#"(?i)(api[_-]?key\s*=\s*['"][^'"]{3,}['"])"#,
                            "Hardcoded API key",
                            "critical",
                        ),
                        (
                            r#"(?i)(secret\s*=\s*['"][^'"]{3,}['"])"#,
                            "Hardcoded secret",
                            "critical",
                        ),
                        (
                            r"(?i)(sk-[a-zA-Z0-9]{20,})",
                            "Exposed API key (sk-...)",
                            "critical",
                        ),
                        (
                            r"(?i)(ghp_[a-zA-Z0-9]{30,})",
                            "Exposed GitHub PAT",
                            "critical",
                        ),
                        // Base64 suspicious (warning)
                        (
                            r"(?i)(base64[._-]?decode|atob)\s*\(",
                            "Base64 decode invocation (potential obfuscation)",
                            "warning",
                        ),
                        (
                            r"[A-Za-z0-9+/]{100,}={0,2}",
                            "Long base64-encoded content (potential obfuscation)",
                            "warning",
                        ),
                    ];
                    SPECS
                        .iter()
                        .map(|(pat, description, severity)| CompiledAuditRule {
                            regex: Regex::new(pat).ok(),
                            description,
                            severity,
                        })
                        .collect()
                });

            enum SkillRootKind {
                Directory,
                Symlink,
                Other,
            }

            enum AuditFileRead {
                Text(String),
                Oversized,
                Symlink,
                Skip,
            }

            fn is_symlink_metadata(meta: &std::fs::Metadata) -> bool {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    meta.file_type().is_symlink()
                        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                }
                #[cfg(not(windows))]
                {
                    meta.file_type().is_symlink()
                }
            }

            async fn classify_skill_root(path: &Path) -> SkillRootKind {
                match tokio::fs::symlink_metadata(path).await {
                    Ok(meta) if is_symlink_metadata(&meta) => SkillRootKind::Symlink,
                    Ok(meta) if meta.is_dir() => SkillRootKind::Directory,
                    _ => SkillRootKind::Other,
                }
            }

            async fn visit_audit_dir(
                dir: &Path,
                stack: &mut Vec<PathBuf>,
                targets: &mut Vec<PathBuf>,
            ) -> std::io::Result<()> {
                let mut rd = tokio::fs::read_dir(dir).await?;
                while let Some(entry) = rd.next_entry().await? {
                    let path = entry.path();
                    let is_real_dir = tokio::fs::symlink_metadata(&path)
                        .await
                        .is_ok_and(|meta| !is_symlink_metadata(&meta) && meta.is_dir());
                    if is_real_dir {
                        stack.push(path);
                    } else {
                        targets.push(path);
                    }
                }
                Ok(())
            }

            async fn collect_audit_entries(root: &Path) -> Vec<PathBuf> {
                let mut targets = Vec::new();
                let mut stack = vec![root.to_path_buf()];
                while let Some(dir) = stack.pop() {
                    let _ = visit_audit_dir(&dir, &mut stack, &mut targets).await;
                }
                targets.sort();
                targets
            }

            async fn open_audit_regular_file(path: &Path) -> std::io::Result<tokio::fs::File> {
                let mut opts = tokio::fs::OpenOptions::new();
                opts.read(true);
                #[cfg(unix)]
                opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
                #[cfg(windows)]
                opts.custom_flags(
                    windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                );
                let file = opts.open(path).await?;
                let meta = file.metadata().await?;
                let regular = (!is_symlink_metadata(&meta) && meta.is_file())
                    .then_some(file)
                    .ok_or(std::io::ErrorKind::InvalidInput)?;
                Ok(regular)
            }

            async fn read_audit_file_bounded(path: &Path) -> std::io::Result<AuditFileRead> {
                use tokio::io::AsyncReadExt;
                let link_meta = tokio::fs::symlink_metadata(path).await?;
                if is_symlink_metadata(&link_meta) {
                    return Ok(AuditFileRead::Symlink);
                }
                let regular = open_audit_regular_file(path).await?;
                let mut bytes = Vec::new();
                let limit = MAX_SKILL_SCAN_FILE_BYTES as u64 + 1;
                regular.take(limit).read_to_end(&mut bytes).await?;
                if bytes.len() > MAX_SKILL_SCAN_FILE_BYTES {
                    return Ok(AuditFileRead::Oversized);
                }
                Ok(match String::from_utf8(bytes) {
                    Ok(text) => AuditFileRead::Text(text),
                    Err(_) => AuditFileRead::Skip,
                })
            }

            fn scan_audit_content(fname: &str, content: &str, findings: &mut Vec<AuditFinding>) {
                for rule in AUDIT_RULES.iter() {
                    if rule.regex.as_ref().is_some_and(|re| re.is_match(content)) {
                        findings.push(AuditFinding {
                            file: fname.to_string(),
                            pattern: rule.description.to_string(),
                            severity: rule.severity,
                        });
                    }
                }
            }

            let mut total = 0u32;
            let mut total_warnings = 0u32;
            let mut total_critical = 0u32;

            if let Ok(mut entries) = tokio::fs::read_dir(&skills_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    let dir_name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    match classify_skill_root(&path).await {
                        SkillRootKind::Directory => {}
                        SkillRootKind::Symlink => {
                            println!("  ⚠ {}: skipped symlink skill directory", dir_name);
                            total_warnings += 1;
                            continue;
                        }
                        SkillRootKind::Other => continue,
                    }
                    total += 1;
                    let mut findings: Vec<AuditFinding> = Vec::new();

                    let all_files = collect_audit_entries(&path).await;

                    for fp in &all_files {
                        let fname = fp
                            .strip_prefix(&path)
                            .unwrap_or(fp)
                            .to_string_lossy()
                            .to_string();
                        match read_audit_file_bounded(fp)
                            .await
                            .unwrap_or(AuditFileRead::Skip)
                        {
                            AuditFileRead::Text(content) => {
                                scan_audit_content(&fname, &content, &mut findings);
                            }
                            AuditFileRead::Oversized => {
                                findings.push(AuditFinding {
                                    file: fname,
                                    pattern: "Skipped oversized file (> 2 MiB limit)".to_string(),
                                    severity: "warning",
                                });
                            }
                            AuditFileRead::Symlink => {
                                findings.push(AuditFinding {
                                    file: fname,
                                    pattern: "Skipped symlink (not followed)".to_string(),
                                    severity: "warning",
                                });
                            }
                            AuditFileRead::Skip => {}
                        }
                    }

                    if findings.is_empty() {
                        println!("  ✓ {} — clean", dir_name);
                    } else {
                        let crit_count =
                            findings.iter().filter(|f| f.severity == "critical").count();
                        let warn_count =
                            findings.iter().filter(|f| f.severity == "warning").count();
                        total_critical += crit_count as u32;
                        total_warnings += warn_count as u32;

                        let icon = if crit_count > 0 { "✗" } else { "⚠" };
                        println!(
                            "  {} {} — {} critical, {} warning(s):",
                            icon, dir_name, crit_count, warn_count
                        );
                        for f in &findings {
                            let sev_icon = if f.severity == "critical" {
                                "CRIT"
                            } else {
                                "WARN"
                            };
                            println!("    [{}] {} — {}", sev_icon, f.file, f.pattern);
                        }
                    }
                }
            }

            println!("\n{}", "=".repeat(50));
            println!("Audited {} skill(s)", total);
            println!("  Critical: {}", total_critical);
            println!("  Warnings: {}", total_warnings);
            if total_critical == 0 && total_warnings == 0 {
                println!("  Status:   All clear ✓");
            } else if total_critical > 0 {
                println!("  Status:   Action required — review critical findings");
            } else {
                println!("  Status:   Review recommended");
            }
        }
