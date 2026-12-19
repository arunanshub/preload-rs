use clap::Parser;
use std::path::{Path, PathBuf};

/// Command line interface for preload-rs.
#[derive(Debug, Parser, Clone)]
#[command(about, long_about, version)]
pub struct Cli {
    /// Path to a configuration file.
    #[arg(short, long, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Path to a directory containing additional TOML config files.
    #[arg(long, value_name = "DIR")]
    pub config_dir: Option<PathBuf>,

    /// Path to the state database.
    #[arg(short, long, value_name = "FILE")]
    pub state: Option<PathBuf>,

    /// Run a single tick and exit.
    #[arg(long)]
    pub once: bool,

    /// Disable persistence entirely.
    #[arg(long)]
    pub no_persist: bool,

    /// Disable prefetch I/O (observe/predict only).
    #[arg(long)]
    pub no_prefetch: bool,

    /// Record every scan to this trace file, appending if it exists. The file
    /// lists every program run, so it is readable only by its owner.
    #[arg(long, value_name = "FILE", conflicts_with = "replay")]
    pub record: Option<PathBuf>,

    /// Replay a recorded trace through the model, log how much of each launch
    /// the predictions covered, and exit. Reads no state and prefetches nothing.
    #[arg(long, value_name = "FILE")]
    pub replay: Option<PathBuf>,

    /// Increase verbosity (-v, -vv, -vvv).
    #[arg(short, long, action = clap::ArgAction::Count)]
    pub verbose: u8,
}

impl Cli {
    /// Resolve configuration paths in precedence order (earlier overridden by later).
    pub fn resolve_config_paths(&self) -> Result<Vec<PathBuf>, std::io::Error> {
        self.resolve_config_paths_in(&ConfigLocations::from_env())
    }

    fn resolve_config_paths_in(
        &self,
        locations: &ConfigLocations,
    ) -> Result<Vec<PathBuf>, std::io::Error> {
        let mut paths = Vec::new();

        if let Some(config) = &self.config {
            ensure_file_exists(config)?;
            paths.push(config.clone());

            if let Some(dir) = &self.config_dir {
                paths.extend(collect_toml(dir, true)?);
            }

            return Ok(paths);
        }

        if locations.system_file.exists() {
            paths.push(locations.system_file.clone());
        }

        if locations.system_dir.is_dir() {
            paths.extend(collect_toml(&locations.system_dir, false)?);
        }

        if let Some(path) = &locations.user_file
            && path.exists()
        {
            paths.push(path.clone());
        }

        if locations.local_file.exists() {
            paths.push(locations.local_file.clone());
        }

        if let Some(dir) = &self.config_dir {
            paths.extend(collect_toml(dir, true)?);
        }

        Ok(paths)
    }
}

/// Where preload-rs looks for configuration when `--config` is not given, in
/// the order GUIDE.md documents. Tests pass their own locations, because the
/// real ones belong to the machine running them.
struct ConfigLocations {
    system_file: PathBuf,
    system_dir: PathBuf,
    user_file: Option<PathBuf>,
    local_file: PathBuf,
}

impl ConfigLocations {
    fn from_env() -> Self {
        let user_dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        Self {
            system_file: PathBuf::from("/etc/preload-rs/config.toml"),
            system_dir: PathBuf::from("/etc/preload-rs/config.d"),
            user_file: user_dir.map(|dir| dir.join("preload-rs").join("config.toml")),
            local_file: PathBuf::from("config.toml"),
        }
    }
}

fn ensure_file_exists(path: &Path) -> Result<(), std::io::Error> {
    if path.exists() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("config file not found: {}", path.display()),
        ))
    }
}

fn collect_toml(dir: &Path, strict: bool) -> Result<Vec<PathBuf>, std::io::Error> {
    if !dir.exists() {
        if strict {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("config directory not found: {}", dir.display()),
            ));
        }
        return Ok(Vec::new());
    }
    if !dir.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("config directory is not a directory: {}", dir.display()),
        ));
    }

    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    fn cli(config: Option<PathBuf>, config_dir: Option<PathBuf>) -> Cli {
        Cli {
            config,
            config_dir,
            state: None,
            once: false,
            no_persist: false,
            no_prefetch: false,
            record: None,
            replay: None,
            verbose: 0,
        }
    }

    fn touch(path: &Path) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        path.to_path_buf()
    }

    fn locations_in(root: &Path) -> ConfigLocations {
        ConfigLocations {
            system_file: root.join("etc/config.toml"),
            system_dir: root.join("etc/config.d"),
            user_file: Some(root.join("home/config.toml")),
            local_file: root.join("cwd/config.toml"),
        }
    }

    /// Later files override earlier ones, so the order decides whose setting
    /// wins: the system's, then the user's, then the directory given on the
    /// command line.
    #[test]
    fn config_files_are_found_in_documented_order() {
        let root = tempfile::tempdir().unwrap();
        let locations = locations_in(root.path());
        let system = touch(&locations.system_file);
        let drop_in_b = touch(&locations.system_dir.join("b.toml"));
        let drop_in_a = touch(&locations.system_dir.join("a.toml"));
        touch(&locations.system_dir.join("README.txt"));
        let user = touch(locations.user_file.as_ref().unwrap());
        let local = touch(&locations.local_file);
        let extra = touch(&root.path().join("extra/override.toml"));

        let paths = cli(None, Some(root.path().join("extra")))
            .resolve_config_paths_in(&locations)
            .unwrap();

        assert_eq!(
            paths,
            vec![system, drop_in_a, drop_in_b, user, local, extra]
        );
    }

    /// A fresh install has none of the default files; that is not an error.
    #[test]
    fn missing_default_locations_are_skipped() {
        let root = tempfile::tempdir().unwrap();

        let paths = cli(None, None)
            .resolve_config_paths_in(&locations_in(root.path()))
            .unwrap();

        assert!(paths.is_empty(), "{paths:?}");
    }

    /// `--config` replaces the default locations; it does not add to them.
    #[test]
    fn explicit_config_replaces_default_locations() {
        let root = tempfile::tempdir().unwrap();
        let locations = locations_in(root.path());
        touch(&locations.system_file);
        touch(locations.user_file.as_ref().unwrap());
        let explicit = touch(&root.path().join("mine.toml"));
        let extra = touch(&root.path().join("extra/override.toml"));

        let paths = cli(Some(explicit.clone()), Some(root.path().join("extra")))
            .resolve_config_paths_in(&locations)
            .unwrap();

        assert_eq!(paths, vec![explicit, extra]);
    }

    /// A mistyped path on the command line must fail loudly, not start the
    /// daemon with defaults.
    #[test]
    fn paths_given_on_the_command_line_must_exist() {
        let root = tempfile::tempdir().unwrap();
        let locations = locations_in(root.path());
        let file = touch(&root.path().join("file.toml"));
        let missing = root.path().join("missing");

        let error = |cli: Cli| cli.resolve_config_paths_in(&locations).unwrap_err().kind();
        assert_eq!(error(cli(Some(missing.clone()), None)), ErrorKind::NotFound);
        assert_eq!(error(cli(None, Some(missing))), ErrorKind::NotFound);
        assert_eq!(error(cli(None, Some(file))), ErrorKind::InvalidInput);
    }
}
