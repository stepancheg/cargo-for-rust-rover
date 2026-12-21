mod cargo_util;
mod cfg;
mod logger;
mod metadata_filter;
mod rust_rover_reverse_engineer;

use std::env;
use std::io;
use std::io::BufWriter;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;

use anyhow::Context;
use serde_json::Value;

use crate::cfg::Config;
use crate::logger::Logger;

fn extract_packages_by_prefixes(
    metadata: &cargo_metadata::Metadata,
    prefixes: &[String],
) -> Vec<String> {
    let mut packages: Vec<String> = metadata
        .packages
        .iter()
        .map(|p| p.name.to_string())
        .filter(|n| prefixes.iter().any(|p| n.starts_with(p.as_str())))
        .collect();
    packages.sort();
    packages
}

fn maybe_overwrite_rust_rover_cargo_check_workspace(
    name: &str,
    args: &[String],
    cargo_bin: &str,
    cargo_args: &[String],
    log: &mut Logger,
) -> anyhow::Result<Vec<String>> {
    // Cheap detect (no packages needed when not RR workspace compile).
    if rust_rover_reverse_engineer::maybe_patch_workspace_to_packages(name, args, &[]).is_none() {
        return Ok(cargo_args.to_vec());
    }
    let metadata = cargo_util::fetch_cargo_metadata(cargo_bin)?;
    let Some(config) = Config::load(&metadata.workspace_root, log)? else {
        return Ok(cargo_args.to_vec());
    };
    let packages = extract_packages_by_prefixes(&metadata, &config.package_prefixes);
    anyhow::ensure!(
        !packages.is_empty(),
        "no packages matching package_prefixes {:?} in cargo metadata",
        config.package_prefixes
    );
    let patched =
        rust_rover_reverse_engineer::maybe_patch_workspace_to_packages(name, args, &packages)
            .expect("RR workspace compile already detected");
    let patched_quoted = shlex::try_join(patched.iter().map(String::as_str))
        .context("failed to shlex-quote patched args")?;
    log.log(format_args!(
        "patched package_prefixes={:?} args={patched_quoted}",
        config.package_prefixes
    ));
    Ok(patched)
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| status.signal().map(|s| 128 + s).unwrap_or(1))
}

fn run_cargo_metadata(
    name: &str,
    target: &str,
    cargo_args: &[String],
    log: &mut Logger,
) -> anyhow::Result<i32> {
    let output = Command::new(target)
        .arg0(name)
        .args(cargo_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("failed to run {target}"))?;

    if !output.status.success() {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(&output.stdout)
            .context("failed to write cargo metadata stdout")?;
        stdout
            .flush()
            .context("failed to flush cargo metadata stdout")?;
        return Ok(exit_code(output.status));
    }

    let mut value: Value =
        serde_json::from_slice(&output.stdout).context("failed to parse cargo metadata json")?;
    let workspace_root = value
        .get("workspace_root")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let config = match workspace_root {
        Some(ref root) => Config::load(root, log)?,
        None => None,
    };

    let Some(config) = config else {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(&output.stdout)
            .context("failed to write cargo metadata stdout")?;
        stdout
            .flush()
            .context("failed to flush cargo metadata stdout")?;
        return Ok(0);
    };

    let stats = metadata_filter::filter_metadata_json(&mut value, &config.package_prefixes)?;
    log.log(format_args!(
        "filtered metadata package_prefixes={:?} members={}->{} packages={}->{} nodes={}->{}",
        config.package_prefixes,
        stats.members_before,
        stats.members_after,
        stats.packages_before,
        stats.packages_after,
        stats.nodes_before,
        stats.nodes_after,
    ));

    let mut stdout = BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut stdout, &value).context("failed to write filtered metadata json")?;
    stdout
        .write_all(b"\n")
        .context("failed to write trailing newline")?;
    stdout
        .flush()
        .context("failed to flush filtered metadata stdout")?;
    Ok(0)
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = env::args().collect();
    let argv0 = args.first().context("argv0 is missing")?;
    anyhow::ensure!(!argv0.is_empty(), "argv0 is empty");
    let name = Path::new(argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .context("argv0 has no file name")?
        .to_owned();
    anyhow::ensure!(!name.is_empty(), "argv0 file name is empty");
    let home = env::var("HOME").context("HOME is not set")?;
    let log_path = format!("{home}/.cargo-for-rust-rover.log");
    let mut log = Logger::open(&log_path);
    let args_quoted =
        shlex::try_join(args.iter().map(String::as_str)).context("failed to shlex-quote args")?;
    log.log(format_args!("name={name} args={args_quoted}"));
    let target = format!("{home}/.cargo/bin/{name}");
    let cargo_args = args.get(1..).unwrap_or(&[]).to_vec();
    if metadata_filter::is_cargo_metadata(&name, &cargo_args) {
        let code = run_cargo_metadata(&name, &target, &cargo_args, &mut log)?;
        process::exit(code);
    }
    let cargo_args = maybe_overwrite_rust_rover_cargo_check_workspace(
        &name,
        &args,
        &target,
        &cargo_args,
        &mut log,
    )?;
    let err = Command::new(&target).arg0(&name).args(&cargo_args).exec();
    Err(err).with_context(|| format!("failed to exec {target}"))
}
