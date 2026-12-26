// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

{
            println!("Security audit of installed skills");
            println!("==================================\n");
            // Only a folder known to be absent means there is nothing to audit.
            if let Ok(false) = tokio::fs::try_exists(&skills_dir).await {
                println!("No skills installed.");
                return Ok(());
            }

            let audits = skill_scan::audit_skills(&skills_dir).await;
            let mut total_warnings = 0u32;
            let mut total_critical = 0u32;

            for (dir_name, audit) in &audits {
                let findings = &audit.findings;
                if findings.is_empty() {
                    if audit.non_utf8_files == 0 {
                        println!("  ✓ {} — clean", dir_name);
                    } else {
                        println!("  {dir_name} — no findings in scanned text");
                    }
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
                    for f in findings {
                        let sev_icon = if f.severity == "critical" {
                            "CRIT"
                        } else {
                            "WARN"
                        };
                        println!("    [{}] {} — {}", sev_icon, f.file, f.pattern);
                    }
                }
                if audit.non_utf8_files != 0 {
                    println!("    [INFO] Skipped {} non-UTF-8 file(s)", audit.non_utf8_files);
                }
            }

            println!("\n{}", "=".repeat(50));
            println!("Audited {} skill(s)", audits.len());
            println!("  Critical: {}", total_critical);
            println!("  Warnings: {}", total_warnings);
            if total_critical == 0 && total_warnings == 0 {
                if audits.iter().any(|(_, audit)| audit.non_utf8_files != 0) {
                    println!("  Status:   All clear for scanned text");
                } else {
                    println!("  Status:   All clear ✓");
                }
            } else if total_critical > 0 {
                println!("  Status:   Action required — review critical findings");
            } else {
                println!("  Status:   Review recommended");
            }
        }
