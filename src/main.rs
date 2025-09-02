use anyhow::{anyhow, Context, Result};
use clap::{Parser, ValueEnum};
use clap::builder::styling::{AnsiColor, Styles};
use colored::*;
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item};
use regex::Regex;
use std::process::Command;


const CARGO_STYLE: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().bold())
    .usage(AnsiColor::Green.on_default().bold())
    .literal(AnsiColor::Cyan.on_default().bold())
    .placeholder(AnsiColor::Cyan.on_default());

 /// Cargo sub‑command to set the version in a Cargo.toml file.
 ///
 /// Default behavior (no arguments supplied) is to increment the patch value of the manifest in the current workding directory by one without creating a backup.
#[derive(Parser, Debug)]
#[command(
    name = "cargo-delta-version",
    author,
    version,
    styles = CARGO_STYLE,
)]
struct Args {
    /// Path to Cargo.toml
    #[arg(short = 'p', long, value_name = "PATH")]
    path: Option<PathBuf>,

    /// Explicit semantic version value to set (see https://semver.org)
    #[arg(short = 's', long, value_name = "VERSION")]
    set: Option<String>,

    /// Portion of semver to increment (major, minor, or patch)
    #[arg(short = 'i', long, value_enum)]
    increment: Option<IncLevel>,

    /// Create a backup Cargo.toml.bak before applying changes
    #[arg(short = 'b', long)]
    backup: bool,

    /// Output changes without applying
    #[arg(short = 'n', long = "dry-run")]
    dry_run: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, ValueEnum, Debug)]
enum IncLevel {
    Major,
    Minor,
    Patch,
}

fn main() -> Result<()> {
    // Strip the spurious "delta-version" argument that Cargo injects.
    // `std::env::args()` yields:
    //   0 → binary path (possibly "cargo" if used as cargo sub-command),
    //   1 → sub‑command name (possibly "delta-version"),
    //   2… → real user‑provided flags.
    let mut raw_args: Vec<String> = std::env::args().collect();

    // If the second element is exactly the sub‑command name, drop it.
    if raw_args.get(1).map(|s| s.as_str()) == Some("delta-version") {
        raw_args.remove(1);
    }

    // Let clap parse the cleaned‑up argument vector.
    let args = Args::parse_from(raw_args);

    // Resolve the Cargo.toml we will edit
    let cargo_toml_path = match args.path {
        // User gave us an explicit path – keep the original validation.
        Some(ref p) => resolve_cargo_toml(p)?,
        // No explicit path -> ask Cargo where the project lives.
        None => {
            let manifest = locate_project_root()
                .context(format!("could not infer Cargo.toml location; try passing `{}` manually", "--path".magenta()))?;
            // `locate-project` already returns the full path to Cargo.toml, so we can skip
            // the extra `resolve_cargo_toml` check, but we keep a tiny sanity guard:
            if manifest.file_name().and_then(|n| n.to_str()) != Some("Cargo.toml") {
                return Err(anyhow!(
                    "unexpected output from `cargo locate-project`: {}",
                    format!("{}", manifest.display()).red()
                ));
            }
            manifest
        }
    };
    println!("🔧 Target: {}",
        format!("{}", cargo_toml_path.display()).blue()
    );

    // Load & parse Cargo.toml (preserves comments/formatting)
    let raw = fs::read_to_string(&cargo_toml_path)
        .with_context(|| format!("Failed to read {}",
                format!("{}", cargo_toml_path.display()).red()))?;
    let mut doc = raw
        .parse::<DocumentMut>()
        .with_context(|| format!("Failed to parse {} as valid TOML",
                "Cargo.toml".red()))?;

    // Get current version
    let cur_version = doc["package"]["version"]
        .as_str()
        .ok_or_else(|| anyhow!(format!("Could not find a `{}` entry",
                    "package.version".red())))?;

    // Compute the new version
    let new_version = if let Some(explicit) = args.set {
        validate_semver(&explicit)
            .with_context(|| format!("Invalid version supplied to '--set': '{}'", explicit.red()))?;
        explicit
    } else {
        let inc = args.increment.unwrap_or(IncLevel::Patch);
        bump_semver(cur_version, inc)?
    };

    // Optional dry‑run
    if args.dry_run {
        eprintln!("⚠️ Dry‑run – {} were changed", "no files".yellow());
        println!("   From: {}", cur_version.red());
        println!("   To:   {}", new_version.green());
        return Ok(());
    }

    // Optional backup
    if args.backup {
        let backup_path = cargo_toml_path.with_extension("toml.bak");
        fs::copy(&cargo_toml_path, &backup_path).with_context(|| {
            format!(
                "Failed to create backup at {}",
                format!("{}", backup_path.display()).magenta()
            )
        })?;
        println!(
            "💾 Backup saved as {}",
            format!("{}", backup_path.display()).cyan()
        );
    }

    // Write the new version back
    doc["package"]["version"] = Item::Value(new_version.clone().into());
    fs::write(&cargo_toml_path, doc.to_string()).with_context(|| {
        format!(
            "Failed to write updated Cargo.toml to {}",
            format!("{}", cargo_toml_path.display()).red()
        )
    })?;

    println!(
        "✅ Updated version to `{}`",
        format!("{}", new_version).green()
    );

    Ok(())
}

fn resolve_cargo_toml(p: &Path) -> Result<PathBuf> {
    if p.is_dir() {
        let cand = p.join("Cargo.toml");
        if cand.is_file() {
            Ok(cand)
        } else {
            Err(anyhow!(
                "Directory '{}' does not contain a Cargo.toml",
                p.display()
            ))
        }
    } else if p.is_file() {
        if p.file_name()
            .and_then(|n| n.to_str())
            .map_or(false, |n| n == "Cargo.toml")
        {
            Ok(p.to_path_buf())
        } else {
            Err(anyhow!(
                "File '{}' is not named Cargo.toml",
                p.display()
            ))
        }
    } else {
        Err(anyhow!("Path '{}' does not exist", p.display()))
    }
}

fn bump_semver(orig: &str, level: IncLevel) -> Result<String> {
    // Separate core version from optional pre‑release / build metadata.
    let (core, suffix) = {
        let dash = orig.find('-');
        let plus = orig.find('+');
        match (dash, plus) {
            (Some(d), Some(p)) if d < p => (&orig[..d], &orig[d..]),
            (Some(_), Some(p)) => (&orig[..p], &orig[p..]),
            (Some(d), None) => (&orig[..d], &orig[d..]),
            (None, Some(p)) => (&orig[..p], &orig[p..]),
            (None, None) => (orig, ""),
        }
    };

    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return Err(anyhow!(
            "Core version '{}' is not MAJOR.MINOR.PATCH",
            core
        ));
    }

    let major: u64 = parts[0].parse()?;
    let minor: u64 = parts[1].parse()?;
    let patch: u64 = parts[2].parse()?;

    let (new_major, new_minor, new_patch) = match level {
        IncLevel::Major => (major + 1, 0, 0),
        IncLevel::Minor => (major, minor + 1, 0),
        IncLevel::Patch => (major, minor, patch + 1),
    };

    Ok(format!("{}.{}.{}{}", new_major, new_minor, new_patch, suffix))
}

/// Validate that `s` is a **full** semantic‑version string according to the
/// PCRE pattern provided at https://semver.org.  The pattern checks:
///   * MAJOR, MINOR, PATCH – non‑negative integers without leading zeros
///   * Optional pre‑release identifiers (dot‑separated)
///   * Optional build‑metadata identifiers (dot‑separated)
///
/// # Examples
/// ```
/// assert!(validate_semver("1.2.3").is_ok());
/// assert!(validate_semver("0.0.1-alpha.1+exp.sha.5114f85").is_ok());
/// assert!(validate_semver("01.2.3").is_err()); // leading zero not allowed
/// ```
fn validate_semver(s: &str) -> Result<()> {
    // Compile the regex once – `lazy_static` (or `once_cell`) guarantees it
    // is constructed on first use and then reused for every call.
    static REGEX: once_cell::sync::Lazy<Regex> =
        once_cell::sync::Lazy::new(|| {
            Regex::new(
                r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)(?:-(?P<prerelease>(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+(?P<buildmetadata>[0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?$"
            )
            .expect("Failed to compile SemVer regex")
        });

    // `is_match` checks the *entire* string because the pattern is anchored
    // with `^` and `$`.  If it fails we give a helpful error.
    if REGEX.is_match(s) {
        Ok(())
    } else {
        Err(anyhow!(
            "Version string '{}' does not conform to SemVer (MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD])",
            s.red()
        ))
    }
}

/// Returns the absolute path to the nearest Cargo.toml, or an error if none is found.
fn locate_project_root() -> Result<PathBuf> {
    // We ask cargo to print only the path (plain format).
    let output = Command::new("cargo")
        .args(&["locate-project", "--message-format", "plain"])
        .output()
        .context(format!("failed to spawn `{}`", "cargo locate-project".red()))?;

    if !output.status.success() {
        // Cargo prints a helpful message on stderr – surface it.
        let err_msg = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "`cargo locate-project` failed: {}",
            format!("{}", err_msg.trim()).red()
        ));
    }

    // The stdout contains the path followed by a newline.
    let path_str = String::from_utf8(output.stdout)
        .context(format!("cargo output was not valid {}", "UTF‑8".red()))?
        .trim()
        .to_owned();

    Ok(PathBuf::from(path_str))
}
