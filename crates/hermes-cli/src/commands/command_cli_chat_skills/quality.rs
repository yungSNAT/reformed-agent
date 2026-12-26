// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

{
            println!("Skill quality scorecard");
            println!("======================\n");
            if let Ok(false) = tokio::fs::try_exists(&skills_dir).await {
                println!("No skills installed.");
                return Ok(());
            }

            let (mut rows, unlisted) = skill_scan::quality_rows(&skills_dir).await;
            if let Some(err) = &unlisted {
                println!("Could not list every skill: {err}");
            }
            if rows.is_empty() {
                if unlisted.is_none() {
                    println!("No skills installed.");
                }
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

            let fallback: Vec<&skill_scan::QualityRow> =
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
