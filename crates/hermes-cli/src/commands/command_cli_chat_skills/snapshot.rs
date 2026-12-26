// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

{
    match name.as_deref().unwrap_or("export") {
        "export" => {
            let output = extra.unwrap_or_else(|| {
                format!(
                    "skills-snapshot-{}.tar.gz",
                    jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S")
                )
            });
            println!("Exporting skills snapshot to: {output}");
            let (skills_root, output_path) =
                (skills_dir.clone(), std::path::PathBuf::from(&output));
            let exported = tokio::task::spawn_blocking(move || {
                skill_snapshot::export_snapshot(&skills_root, &output_path)
            })
            .await
            .map_err(std::io::Error::from)??;
            match exported {
                Some(skipped) => {
                    println!("Snapshot exported to: {output}");
                    if skipped > 0 {
                        println!("Skipped {skipped} symlinks or special files; snapshots hold regular files and directories only.");
                    }
                }
                None => println!("No skills directory found."),
            }
        }
        "import" => {
            let input = extra.ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing snapshot path. Usage: hermes skills snapshot import <path>".into(),
                )
            })?;
            println!("Importing skills snapshot from: {input}");
            let (skills_root, input_path) = (skills_dir.clone(), std::path::PathBuf::from(&input));
            tokio::task::spawn_blocking(move || {
                skill_snapshot::import_snapshot(&skills_root, &input_path)
            })
            .await
            .map_err(std::io::Error::from)??;
            println!("Snapshot imported successfully.");
        }
        _ => println!("Usage: hermes skills snapshot export|import [path]"),
    }
}
