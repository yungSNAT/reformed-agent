// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `reformed profile` subcommand dispatch and handlers.

use std::path::{Path, PathBuf};

use hermes_cli::cli::ProfileArgs;
use hermes_core::AgentError;
use serde_yaml::Value as YamlValue;

use crate::profile_export;
use crate::profile_platform::{delete_profile_action, lock_profiles_dir_if_exists, ProfileDirLock};
use crate::profile_store::{
    apply_profile_to_config, build_created_yaml, cfg_err, cli_config_dir, io_err,
    list_profile_stems, load_profile_aliases, load_profile_yaml, profile_alias_label,
    profile_aliases_path, read_active_profile_name, resolve_profile_name,
    resolve_profile_yaml_path, save_profile_aliases, save_profile_yaml, validate_profile_name,
    write_active_profile_name, ystr, ProfileAliases,
};
use crate::{load_config, Cli};

fn non_empty(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

async fn exists(path: &Path) -> bool {
    tokio::fs::try_exists(path).await.unwrap_or(false)
}

async fn check_import_target(target_path: &Path, yes: bool) -> Result<(), AgentError> {
    if !exists(target_path).await {
        return Ok(());
    }
    if tokio::fs::metadata(target_path).await?.is_dir() {
        return Err(cfg_err(format!(
            "Refusing to import profile: target path is a directory ({})",
            target_path.display()
        )));
    }
    if !yes {
        return Err(cfg_err(format!(
            "Target profile exists at {} (re-run with -y to overwrite)",
            target_path.display()
        )));
    }
    Ok(())
}

pub(crate) struct ProfileCtx {
    config_dir: PathBuf,
    profiles_dir: PathBuf,
    aliases_path: PathBuf,
}

impl ProfileCtx {
    pub(crate) fn open(cli: &Cli) -> Result<(Self, ProfileAliases), AgentError> {
        let config_dir = cli_config_dir(cli);
        let profiles_dir = config_dir.join("profiles");
        let aliases_path = profile_aliases_path(&profiles_dir);
        let aliases = load_profile_aliases(&aliases_path)?;
        Ok((
            Self {
                config_dir,
                profiles_dir,
                aliases_path,
            },
            aliases,
        ))
    }

    fn profile_path(&self, name: &str) -> PathBuf {
        self.profiles_dir.join(format!("{name}.yaml"))
    }

    fn find_profile(&self, resolved: &str, prefix: &str) -> Result<PathBuf, AgentError> {
        resolve_profile_yaml_path(&self.profiles_dir, resolved)
            .ok_or_else(|| cfg_err(format!("{prefix} '{resolved}' not found")))
    }

    async fn locked_aliases(&self) -> Result<(Option<ProfileDirLock>, ProfileAliases), AgentError> {
        let lock = lock_profiles_dir_if_exists(&self.profiles_dir).await?;
        Ok((lock, load_profile_aliases(&self.aliases_path)?))
    }

    fn resolve_existing(
        &self,
        aliases: &ProfileAliases,
        requested: &str,
        label: &str,
    ) -> Result<(String, PathBuf), AgentError> {
        let resolved = resolve_profile_name(requested, aliases);
        let path = resolve_profile_yaml_path(&self.profiles_dir, &resolved).ok_or_else(|| {
            cfg_err(format!(
                "{label} '{requested}' not found (resolved to '{resolved}')"
            ))
        })?;
        Ok((resolved, path))
    }

    fn maybe_bind_alias(
        &self,
        aliases: &mut ProfileAliases,
        args: &ProfileArgs,
        target: &str,
    ) -> Result<(), AgentError> {
        let alias = (!args.no_alias)
            .then(|| non_empty(args.alias_name.clone().or_else(|| args.secondary.clone())))
            .flatten();
        if let Some(alias) = alias {
            aliases.insert(alias.clone(), target.to_owned());
            save_profile_aliases(&self.aliases_path, aliases)?;
            println!("Added alias '{alias}' -> '{target}'.");
        }
        Ok(())
    }

    pub(crate) async fn show(
        &self,
        cli: &Cli,
        aliases: &ProfileAliases,
        name: Option<String>,
    ) -> Result<(), AgentError> {
        if let Some(requested) = name {
            let (_, path) = self.resolve_existing(aliases, &requested, "profile")?;
            let raw = tokio::fs::read_to_string(&path)
                .await
                .map_err(|e| io_err("read", &path, e))?;
            println!("{raw}");
            return Ok(());
        }
        let cfg = load_config(cli.config_dir.as_deref()).map_err(|e| cfg_err(e.to_string()))?;
        let active =
            read_active_profile_name(&self.profiles_dir).unwrap_or_else(|| "(none)".to_owned());
        println!("Current profile:\n  Active:      {active}");
        if let Some(label) = profile_alias_label(aliases, &active) {
            let (k, v) = label
                .strip_prefix("alias: ")
                .map(|v| ("Alias:      ", v))
                .unwrap_or_else(|| ("Aliases:    ", label.trim_start_matches("aliases: ")));
            println!("  {k} {v}");
        }
        println!(
            "  Model:       {}\n  Personality: {}\n  Max turns:   {}\n\nUse `reformed profile list` to see all profiles.",
            cfg.model.as_deref().unwrap_or("gpt-5.5"),
            cfg.personality.as_deref().unwrap_or("default"),
            cfg.max_turns
        );
        Ok(())
    }

    pub(crate) async fn list(&self, aliases: &ProfileAliases) {
        if !exists(&self.profiles_dir).await {
            println!("No profiles directory found. Run `reformed setup` first.");
            return;
        }
        let active = read_active_profile_name(&self.profiles_dir);
        let dir = self.profiles_dir.clone();
        let mut entries = tokio::task::spawn_blocking(move || list_profile_stems(&dir))
            .await
            .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
        entries.sort();
        if entries.is_empty() {
            println!("No profiles found. Create one with `reformed profile create <name>`.");
            return;
        }
        println!("Available profiles:");
        for name in &entries {
            let mark = if active.as_deref() == Some(name.as_str()) {
                "*"
            } else {
                " "
            };
            let alias = profile_alias_label(aliases, name)
                .map(|l| format!(" ({l})"))
                .unwrap_or_default();
            println!("{mark} {name}{alias}");
        }
        if !aliases.is_empty() {
            println!("\nAliases:");
            for (alias, target) in aliases {
                println!("  {alias} -> {target}");
            }
        }
    }

    /// The settings `profile use` would overwrite in `config.yaml`.
    fn current_settings(&self) -> Result<YamlValue, AgentError> {
        let (disk, _) = hermes_config::UserConfigEdit::open(&self.config_dir.join("config.yaml"))
            .map_err(|e| cfg_err(format!("config.yaml: {e}")))?;
        let mut map = serde_yaml::Mapping::new();
        map.insert(ystr("max_turns"), disk.max_turns.into());
        for (key, value) in [("model", disk.model), ("personality", disk.personality)] {
            if let Some(value) = value {
                map.insert(ystr(key), YamlValue::String(value));
            }
        }
        Ok(YamlValue::Mapping(map))
    }

    /// The profile a new one starts from, and whether all of it is copied.
    /// With no clone option, that is the current settings.
    fn load_source_yaml(
        &self,
        aliases: &ProfileAliases,
        args: &ProfileArgs,
    ) -> Result<(YamlValue, bool), AgentError> {
        let from = non_empty(args.clone_from.clone());
        if !(args.clone || args.clone_all || from.is_some()) {
            return Ok((self.current_settings()?, false));
        }
        let src = from
            .map(|s| resolve_profile_name(&s, aliases))
            .or_else(|| read_active_profile_name(&self.profiles_dir))
            .ok_or_else(|| {
                cfg_err("profile create --clone/--clone-all/--clone-from requires a source profile")
            })?;
        let path = self.find_profile(&src, "clone source profile")?;
        Ok((load_profile_yaml(&path)?, args.clone_all))
    }

    pub(crate) async fn create(&self, args: ProfileArgs) -> Result<(), AgentError> {
        let raw_name = args.name.as_deref().ok_or_else(|| {
            cfg_err("Missing profile name. Usage: reformed profile create <name>")
        })?;
        let name = validate_profile_name(raw_name)?;
        tokio::fs::create_dir_all(&self.profiles_dir)
            .await
            .map_err(|e| AgentError::Io(format!("Failed to create profiles dir: {e}")))?;
        let (_lock, mut aliases) = self.locked_aliases().await?;
        let path = self.profile_path(&name);
        if exists(&path).await {
            return Err(cfg_err(format!(
                "Profile '{name}' already exists at {}",
                path.display()
            )));
        }
        let (source, full) = self.load_source_yaml(&aliases, &args)?;
        let yaml = build_created_yaml(&name, &source, full, args.no_skills);
        save_profile_yaml(&path, &yaml)?;
        println!("Created profile '{name}' at {}", path.display());
        self.maybe_bind_alias(&mut aliases, &args, &name)
    }

    pub(crate) async fn use_profile(&self, name: Option<String>) -> Result<(), AgentError> {
        let requested = name
            .ok_or_else(|| cfg_err("Missing profile name. Usage: reformed profile use <name>"))?;
        let (_lock, aliases) = self.locked_aliases().await?;
        let (resolved, path) = self.resolve_existing(&aliases, &requested, "Profile")?;
        let value = load_profile_yaml(&path)?;
        let (mut disk, edit) =
            hermes_config::UserConfigEdit::open(&self.config_dir.join("config.yaml"))
                .map_err(|e| cfg_err(e.to_string()))?;
        apply_profile_to_config(&mut disk, &value);
        edit.save(&disk).map_err(|e| cfg_err(e.to_string()))?;
        write_active_profile_name(&self.profiles_dir, &resolved)?;
        println!("Activated profile '{resolved}' (requested '{requested}').");
        Ok(())
    }

    fn remove_alias(
        &self,
        aliases: &mut ProfileAliases,
        args: ProfileArgs,
    ) -> Result<(), AgentError> {
        let alias = args
            .alias_name
            .or(args.name)
            .or(args.secondary)
            .ok_or_else(|| cfg_err("profile alias --remove <alias>"))?;
        let key = alias.trim();
        if aliases.remove(key).is_some() {
            save_profile_aliases(&self.aliases_path, aliases)?;
            println!("Removed alias '{key}'.");
        } else {
            println!("Alias '{key}' not found.");
        }
        Ok(())
    }

    fn set_alias(&self, aliases: &mut ProfileAliases, args: ProfileArgs) -> Result<(), AgentError> {
        let usage = "profile alias usage: reformed profile alias <target> --name <alias>";
        let target = args.name.ok_or_else(|| cfg_err(usage))?;
        let alias = args
            .alias_name
            .or(args.secondary)
            .ok_or_else(|| cfg_err(usage))?;
        let resolved = resolve_profile_name(&target, aliases);
        self.find_profile(&resolved, "Alias target profile")?;
        let key = alias.trim().to_owned();
        aliases.insert(key.clone(), resolved.clone());
        save_profile_aliases(&self.aliases_path, aliases)?;
        println!("Alias '{key}' -> '{resolved}'");
        Ok(())
    }

    async fn alias(&self, args: ProfileArgs) -> Result<(), AgentError> {
        let (_lock, mut aliases) = self.locked_aliases().await?;
        if args.remove {
            self.remove_alias(&mut aliases, args)
        } else {
            self.set_alias(&mut aliases, args)
        }
    }

    fn sync_renamed(
        &self,
        new_path: &Path,
        aliases: &mut ProfileAliases,
        (old_requested, old_resolved, new_name): (&str, &str, &str),
    ) -> Result<(), AgentError> {
        if let Ok(mut value) = load_profile_yaml(new_path) {
            if let Some(map) = value.as_mapping_mut() {
                map.insert(ystr("name"), ystr(new_name));
                let _ = save_profile_yaml(new_path, &value);
            }
        }
        for target in aliases.values_mut().filter(|t| *t == old_resolved) {
            *target = new_name.to_owned();
        }
        if let Some(target) = aliases.remove(old_requested) {
            aliases.insert(new_name.to_owned(), target);
        }
        save_profile_aliases(&self.aliases_path, aliases)?;
        if read_active_profile_name(&self.profiles_dir).as_deref() == Some(old_resolved) {
            write_active_profile_name(&self.profiles_dir, new_name)?;
        }
        Ok(())
    }

    async fn rename(&self, args: ProfileArgs) -> Result<(), AgentError> {
        let (Some(old_requested), Some(raw_new)) = (args.name, args.secondary) else {
            return Err(cfg_err(
                "profile rename usage: reformed profile rename <old> <new>",
            ));
        };
        let new_name = validate_profile_name(&raw_new)?;
        let (_lock, mut aliases) = self.locked_aliases().await?;
        let old_resolved = resolve_profile_name(&old_requested, &aliases);
        let old_path = self.find_profile(&old_resolved, "Profile")?;
        let new_path = self.profile_path(&new_name);
        if exists(&new_path).await {
            return Err(cfg_err(format!(
                "Target profile '{new_name}' already exists"
            )));
        }
        tokio::fs::rename(&old_path, &new_path).await.map_err(|e| {
            AgentError::Io(format!(
                "rename {} -> {}: {e}",
                old_path.display(),
                new_path.display()
            ))
        })?;
        let names = (&*old_requested, &*old_resolved, &*new_name);
        self.sync_renamed(&new_path, &mut aliases, names)?;
        println!("Renamed profile '{old_resolved}' -> '{new_name}'");
        Ok(())
    }

    async fn export(&self, aliases: &ProfileAliases, args: ProfileArgs) -> Result<(), AgentError> {
        let target = match args.name {
            Some(n) => resolve_profile_name(&n, aliases),
            None => read_active_profile_name(&self.profiles_dir)
                .ok_or_else(|| cfg_err("profile export: no active profile and no name provided"))?,
        };
        let source = self.find_profile(&target, "Profile")?;
        let out = args
            .output
            .unwrap_or_else(|| format!("{target}.profile.yaml"));
        profile_export::export_profile_yaml(&source, Path::new(&out)).await?;
        println!("Exported profile '{target}' to {out}");
        Ok(())
    }

    fn load_import_source(args: &ProfileArgs) -> Result<(PathBuf, String, YamlValue), AgentError> {
        let source_path = PathBuf::from(
            args.name
                .as_deref()
                .ok_or_else(|| cfg_err("profile import usage: reformed profile import <path>"))?,
        );
        if !source_path.exists() {
            return Err(cfg_err(format!(
                "profile import source not found: {}",
                source_path.display()
            )));
        }
        let mut value = load_profile_yaml(&source_path)?;
        let raw_name = args.import_name.clone().unwrap_or_else(|| {
            source_path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        let target_name = validate_profile_name(&raw_name)?;
        if let Some(map) = value.as_mapping_mut() {
            map.insert(ystr("name"), ystr(&target_name));
        }
        Ok((source_path, target_name, value))
    }

    async fn import(&self, args: ProfileArgs) -> Result<(), AgentError> {
        let (source_path, target_name, value) = Self::load_import_source(&args)?;
        tokio::fs::create_dir_all(&self.profiles_dir)
            .await
            .map_err(|e| io_err("mkdir", &self.profiles_dir, e))?;
        let (_lock, mut aliases) = self.locked_aliases().await?;
        let target_path = self.profile_path(&target_name);
        check_import_target(&target_path, args.yes).await?;
        save_profile_yaml(&target_path, &value)?;
        self.maybe_bind_alias(&mut aliases, &args, &target_name)?;
        println!(
            "Imported profile '{target_name}' from {}",
            source_path.display()
        );
        Ok(())
    }

    pub(crate) async fn delete(
        &self,
        aliases: &mut ProfileAliases,
        name: Option<&str>,
        yes: bool,
    ) -> Result<(), AgentError> {
        delete_profile_action(&self.profiles_dir, &self.aliases_path, aliases, name, yes).await
    }

    pub(crate) async fn dispatch_more(
        &self,
        aliases: &ProfileAliases,
        action: &str,
        args: ProfileArgs,
    ) -> Result<(), AgentError> {
        match action {
            "alias" => self.alias(args).await,
            "rename" => self.rename(args).await,
            "export" => self.export(aliases, args).await,
            _ => self.import(args).await,
        }
    }
}
