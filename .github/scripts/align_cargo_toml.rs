//! Raise direct Cargo.toml requirements to the versions resolved in Cargo.lock.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    process,
};

const ALIGN_TABLES: [&str; 2] = ["dependencies", "dev-dependencies"];

struct Args {
    manifest: PathBuf,
    lockfile: PathBuf,
    check: bool,
}

struct Package {
    name: Option<String>,
    version: Option<String>,
    has_source: bool,
    dependencies: Vec<String>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let resolved = parse_lockfile(&args.lockfile)?;
    let original = fs::read_to_string(&args.manifest)
        .map_err(|error| format!("reading {}: {error}", args.manifest.display()))?;
    let (updated, changes) = align_manifest(&original, &resolved)?;

    if changes.is_empty() {
        println!("Cargo.toml requirements already match Cargo.lock");
        return Ok(());
    }

    for change in &changes {
        println!("{change}");
    }

    if args.check {
        return Err("Cargo.toml is not aligned with Cargo.lock".to_string());
    }

    fs::write(&args.manifest, updated)
        .map_err(|error| format!("writing {}: {error}", args.manifest.display()))?;
    Ok(())
}

fn parse_args() -> Result<Args, String> {
    let mut manifest = PathBuf::from("Cargo.toml");
    let mut lockfile = PathBuf::from("Cargo.lock");
    let mut check = false;
    let mut args = env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--manifest" => {
                manifest = PathBuf::from(next_value(&mut args, "--manifest")?);
            },
            "--lockfile" => {
                lockfile = PathBuf::from(next_value(&mut args, "--lockfile")?);
            },
            "--check" => check = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(Args { manifest, lockfile, check })
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next().ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_lockfile(lock_path: &Path) -> Result<BTreeMap<String, String>, String> {
    let contents = fs::read_to_string(lock_path)
        .map_err(|error| format!("reading {}: {error}", lock_path.display()))?;

    let mut packages = Vec::new();
    let mut current: Option<Package> = None;
    let mut in_deps = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line == "[[package]]" {
            if let Some(package) = current.take() {
                packages.push(package);
            }
            current = Some(Package {
                name: None,
                version: None,
                has_source: false,
                dependencies: Vec::new(),
            });
            in_deps = false;
            continue;
        }

        let Some(package) = current.as_mut() else {
            continue;
        };

        if in_deps {
            if line == "]" {
                in_deps = false;
                continue;
            }
            if let Some(dependency) = quoted_value(line) {
                package.dependencies.push(dependency.to_string());
            }
            continue;
        }

        if line == "dependencies = [" {
            in_deps = true;
            continue;
        }
        if package.name.is_none()
            && let Some(name) = assigned_quoted(line, "name")
        {
            package.name = Some(name.to_string());
            continue;
        }
        if package.version.is_none()
            && let Some(version) = assigned_quoted(line, "version")
        {
            package.version = Some(version.to_string());
            continue;
        }
        if line.starts_with("source = ") {
            package.has_source = true;
        }
    }

    if let Some(package) = current {
        packages.push(package);
    }

    let root = packages
        .iter()
        .find(|package| package.name.is_some() && !package.has_source)
        .ok_or_else(|| format!("could not find the root package in {}", lock_path.display()))?;

    let mut versions_by_name: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for package in &packages {
        if let (Some(name), Some(version)) = (&package.name, &package.version) {
            versions_by_name.entry(name).or_default().insert(version);
        }
    }

    let mut resolved = BTreeMap::new();
    for dependency in &root.dependencies {
        let mut parts = dependency.split_whitespace();
        let name = parts.next().ok_or_else(|| "empty lockfile dependency entry".to_string())?;
        if let Some(version) = parts.next() {
            resolved.insert(name.to_string(), version.to_string());
            continue;
        }

        let versions = versions_by_name.get(name).cloned().unwrap_or_default();
        let Some(version) = versions.iter().next().filter(|_| versions.len() == 1) else {
            return Err(format!(
                "could not resolve a unique locked version for direct dependency {name}"
            ));
        };
        resolved.insert(name.to_string(), (*version).to_string());
    }

    Ok(resolved)
}

fn align_manifest(
    manifest_text: &str,
    resolved: &BTreeMap<String, String>,
) -> Result<(String, Vec<String>), String> {
    let lines: Vec<&str> = manifest_text.split_inclusive('\n').collect();
    let mut output = String::new();
    let mut changes = Vec::new();
    let mut table = String::new();
    let mut index = 0;

    while index < lines.len() {
        let line = lines[index];
        let stripped = line.trim();

        if let Some(name) = table_name(stripped) {
            table = name.to_string();
            output.push_str(line);
            index += 1;
            continue;
        }

        let Some(dep_name) = dependency_name(stripped).filter(|_| is_align_table(&table)) else {
            output.push_str(line);
            index += 1;
            continue;
        };

        let mut block = String::from(line);
        let mut brace_depth = brace_delta(line);
        while brace_depth > 0 && index + 1 < lines.len() {
            index += 1;
            block.push_str(lines[index]);
            brace_depth += brace_delta(lines[index]);
        }

        let Some(locked) = resolved.get(dep_name) else {
            output.push_str(&block);
            index += 1;
            continue;
        };

        let current = current_manifest_version(&block).ok_or_else(|| {
            format!("could not read version for dependency {dep_name} in Cargo.toml")
        })?;

        if current == locked {
            output.push_str(&block);
            index += 1;
            continue;
        }

        output.push_str(&replace_manifest_version(&block, locked)?);
        changes.push(format!("{dep_name}: {current} -> {locked}"));
        index += 1;
    }

    Ok((output, changes))
}

fn is_align_table(table: &str) -> bool {
    ALIGN_TABLES.contains(&table)
}

fn table_name(line: &str) -> Option<&str> {
    line.strip_prefix('[')?.strip_suffix(']')
}

fn dependency_name(line: &str) -> Option<&str> {
    let (name, rest) = line.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || rest.trim().is_empty() {
        return None;
    }
    if name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
        Some(name)
    } else {
        None
    }
}

fn current_manifest_version(block: &str) -> Option<&str> {
    if let Some(version) = assigned_quoted(block, "version") {
        return Some(version);
    }

    let (_, rest) = block.split_once('=')?;
    quoted_value(rest)
}

fn replace_manifest_version(block: &str, new_version: &str) -> Result<String, String> {
    if let Some(updated) = replace_assigned_quoted(block, "version", new_version) {
        return Ok(updated);
    }

    let (prefix, rest) = block
        .split_once('=')
        .ok_or_else(|| format!("could not update version in dependency declaration:\n{block}"))?;
    let replaced = replace_first_quoted(rest, new_version)
        .ok_or_else(|| format!("could not update version in dependency declaration:\n{block}"))?;
    Ok(format!("{prefix}={replaced}"))
}

fn assigned_quoted<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(key) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        return quoted_value(rest);
    }
    None
}

fn replace_assigned_quoted(text: &str, key: &str, new_version: &str) -> Option<String> {
    let mut replaced = false;
    let mut output = String::new();

    for line in text.split_inclusive('\n') {
        if !replaced && let Some(updated) = replace_assigned_quoted_line(line, key, new_version) {
            output.push_str(&updated);
            replaced = true;
        } else {
            output.push_str(line);
        }
    }

    replaced.then_some(output)
}

fn replace_assigned_quoted_line(line: &str, key: &str, new_version: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let indent_len = line.len() - trimmed.len();
    let rest = trimmed.strip_prefix(key)?.trim_start().strip_prefix('=')?;
    let replaced = replace_first_quoted(rest, new_version)?;
    Some(format!("{}{key} ={replaced}", &line[..indent_len]))
}

fn quoted_value(text: &str) -> Option<&str> {
    let start = text.find('"')? + 1;
    let end = text[start..].find('"')? + start;
    Some(&text[start..end])
}

fn replace_first_quoted(text: &str, new_version: &str) -> Option<String> {
    let start = text.find('"')?;
    let end = text[start + 1..].find('"')? + start + 1;
    Some(format!("{}\"{new_version}\"{}", &text[..start], &text[end + 1..]))
}

fn brace_delta(line: &str) -> i32 {
    line.chars().fold(0, |depth, ch| match ch {
        '{' => depth + 1,
        '}' => depth - 1,
        _ => depth,
    })
}
