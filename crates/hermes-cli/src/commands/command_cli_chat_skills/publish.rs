// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

{
            skills_publish::run(
                name,
                &skills_dir,
                |skill_name, skill_path| {
                    let mut tar_buf = Vec::new();
                    let enc = flate2::write::GzEncoder::new(
                        &mut tar_buf,
                        flate2::Compression::default(),
                    );
                    package_skill_tarball_into(enc, skill_name, skill_path)?;
                    Ok(tar_buf)
                },
            )
            .await?;
        }
