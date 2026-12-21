use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;

use anyhow::Context;
use serde_json::Value;

/// Counts before and after filtering `cargo metadata` JSON.
pub(crate) struct FilterStats {
    pub(crate) members_before: usize,
    pub(crate) members_after: usize,
    pub(crate) packages_before: usize,
    pub(crate) packages_after: usize,
    pub(crate) nodes_before: usize,
    pub(crate) nodes_after: usize,
}

/// Returns true if this invocation is a `cargo metadata` command whose stdout
/// should be filtered.
pub(crate) fn is_cargo_metadata(name: &str, cargo_args: &[String]) -> bool {
    if name != "cargo" {
        return false;
    }
    let rest = match cargo_args.first().map(String::as_str) {
        Some(first) if first.starts_with('+') => &cargo_args[1..],
        _ => cargo_args,
    };
    if rest.first().map(String::as_str) != Some("metadata") {
        return false;
    }
    !rest
        .iter()
        .skip(1)
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version"))
}

fn matches_prefixes(name: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|p| name.starts_with(p.as_str()))
}

/// Filters a `cargo metadata --format-version 1` JSON object in place so that
/// only workspace members matching `prefixes` and their transitive dependencies
/// remain.
pub(crate) fn filter_metadata_json(
    value: &mut Value,
    prefixes: &[String],
) -> anyhow::Result<FilterStats> {
    let root_obj = value
        .as_object_mut()
        .context("cargo metadata output is not a JSON object")?;

    let (members_before, packages_before, nodes_before, kept_members, reachable) = {
        let packages = root_obj
            .get("packages")
            .and_then(Value::as_array)
            .context("cargo metadata output is missing packages array")?;
        let workspace_members = root_obj
            .get("workspace_members")
            .and_then(Value::as_array)
            .context("cargo metadata output is missing workspace_members array")?;

        let mut id_to_name: HashMap<&str, &str> = HashMap::with_capacity(packages.len());
        for pkg in packages {
            if let (Some(id), Some(name)) = (
                pkg.get("id").and_then(Value::as_str),
                pkg.get("name").and_then(Value::as_str),
            ) {
                id_to_name.insert(id, name);
            }
        }

        let mut kept_members: HashSet<String> = HashSet::new();
        for member in workspace_members {
            if let Some(id) = member.as_str()
                && let Some(name) = id_to_name.get(id)
                && matches_prefixes(name, prefixes)
            {
                kept_members.insert(id.to_owned());
            }
        }

        anyhow::ensure!(
            !kept_members.is_empty(),
            "no workspace members matching package_prefixes {prefixes:?} in cargo metadata"
        );

        let mut nodes_before = 0;
        let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
        if let Some(nodes) = root_obj
            .get("resolve")
            .and_then(Value::as_object)
            .and_then(|r| r.get("nodes"))
            .and_then(Value::as_array)
        {
            nodes_before = nodes.len();
            adj.reserve(nodes.len());
            for node in nodes {
                let Some(id) = node.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let mut edges = Vec::new();
                if let Some(deps) = node.get("dependencies").and_then(Value::as_array) {
                    for dep in deps {
                        if let Some(dep_id) = dep.as_str() {
                            edges.push(dep_id);
                        }
                    }
                }
                if let Some(deps) = node.get("deps").and_then(Value::as_array) {
                    for dep in deps {
                        if let Some(dep_id) = dep.get("pkg").and_then(Value::as_str) {
                            edges.push(dep_id);
                        }
                    }
                }
                adj.insert(id, edges);
            }
        }

        let mut visited: HashSet<&str> = HashSet::with_capacity(kept_members.len());
        let mut queue: VecDeque<&str> = VecDeque::with_capacity(kept_members.len());
        for id in &kept_members {
            if visited.insert(id.as_str()) {
                queue.push_back(id.as_str());
            }
        }
        while let Some(curr) = queue.pop_front() {
            if let Some(neighbors) = adj.get(curr) {
                for &next in neighbors {
                    if visited.insert(next) {
                        queue.push_back(next);
                    }
                }
            }
        }

        let reachable: HashSet<String> = visited.into_iter().map(str::to_owned).collect();
        (
            workspace_members.len(),
            packages.len(),
            nodes_before,
            kept_members,
            reachable,
        )
    };

    let members_after = if let Some(workspace_members) = root_obj
        .get_mut("workspace_members")
        .and_then(Value::as_array_mut)
    {
        workspace_members.retain(|v| {
            v.as_str()
                .map(|id| kept_members.contains(id))
                .unwrap_or(false)
        });
        workspace_members.len()
    } else {
        0
    };

    if let Some(default_members) = root_obj
        .get_mut("workspace_default_members")
        .and_then(Value::as_array_mut)
    {
        default_members.retain(|v| {
            v.as_str()
                .map(|id| kept_members.contains(id))
                .unwrap_or(false)
        });
    }

    let packages_after =
        if let Some(packages) = root_obj.get_mut("packages").and_then(Value::as_array_mut) {
            packages.retain(|v| {
                v.get("id")
                    .and_then(Value::as_str)
                    .map(|id| reachable.contains(id))
                    .unwrap_or(false)
            });
            packages.len()
        } else {
            0
        };

    let mut nodes_after = 0;
    if let Some(resolve) = root_obj.get_mut("resolve").and_then(Value::as_object_mut) {
        if let Some(nodes) = resolve.get_mut("nodes").and_then(Value::as_array_mut) {
            nodes.retain(|v| {
                v.get("id")
                    .and_then(Value::as_str)
                    .map(|id| reachable.contains(id))
                    .unwrap_or(false)
            });
            nodes_after = nodes.len();
        }
        let prune_root = resolve
            .get("root")
            .and_then(Value::as_str)
            .map(|id| !reachable.contains(id))
            .unwrap_or(false);
        if prune_root {
            resolve.insert("root".to_owned(), Value::Null);
        }
    }

    Ok(FilterStats {
        members_before,
        members_after,
        packages_before,
        packages_after,
        nodes_before,
        nodes_after,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use serde_json::json;

    use crate::metadata_filter::filter_metadata_json;
    use crate::metadata_filter::is_cargo_metadata;

    #[test]
    fn detects_metadata_commands() {
        let plain: Vec<String> = ["metadata", "--format-version", "1"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(is_cargo_metadata("cargo", &plain));

        let with_toolchain: Vec<String> = ["+1.100.1", "metadata", "--format-version", "1"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(is_cargo_metadata("cargo", &with_toolchain));

        let help: Vec<String> = ["metadata", "--help"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(!is_cargo_metadata("cargo", &help));

        let check: Vec<String> = ["check", "--workspace"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(!is_cargo_metadata("cargo", &check));
        assert!(!is_cargo_metadata("rustc", &plain));
    }

    #[test]
    fn filters_members_and_keeps_transitive_deps() {
        let mut meta = json!({
            "packages": [
                { "id": "id-hades-a", "name": "xai-hades-a" },
                { "id": "id-shared", "name": "xai-common" },
                { "id": "id-ext-used", "name": "serde" },
                { "id": "id-other", "name": "other-service" },
                { "id": "id-ext-unused", "name": "unused-crate" }
            ],
            "workspace_members": ["id-hades-a", "id-shared", "id-other"],
            "workspace_default_members": ["id-hades-a", "id-other"],
            "resolve": {
                "nodes": [
                    {
                        "id": "id-hades-a",
                        "dependencies": ["id-shared"],
                        "deps": [{ "name": "xai_common", "pkg": "id-shared" }]
                    },
                    {
                        "id": "id-shared",
                        "dependencies": ["id-ext-used"],
                        "deps": [{ "name": "serde", "pkg": "id-ext-used" }]
                    },
                    {
                        "id": "id-ext-used",
                        "dependencies": [],
                        "deps": []
                    },
                    {
                        "id": "id-other",
                        "dependencies": ["id-ext-unused"],
                        "deps": [{ "name": "unused_crate", "pkg": "id-ext-unused" }]
                    },
                    {
                        "id": "id-ext-unused",
                        "dependencies": [],
                        "deps": []
                    }
                ],
                "root": "id-other"
            },
            "workspace_root": "/repo",
            "version": 1
        });

        let prefixes = vec!["xai-hades".to_owned()];
        let stats = filter_metadata_json(&mut meta, &prefixes).unwrap();

        assert_eq!(3, stats.members_before);
        assert_eq!(1, stats.members_after);
        assert_eq!(5, stats.packages_before);
        assert_eq!(3, stats.packages_after);
        assert_eq!(5, stats.nodes_before);
        assert_eq!(3, stats.nodes_after);

        assert_eq!(json!(["id-hades-a"]), meta["workspace_members"]);
        assert_eq!(json!(["id-hades-a"]), meta["workspace_default_members"]);
        let pkg_ids: Vec<&str> = meta["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert_eq!(vec!["id-hades-a", "id-shared", "id-ext-used"], pkg_ids);
        let node_ids: Vec<&str> = meta["resolve"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert_eq!(vec!["id-hades-a", "id-shared", "id-ext-used"], node_ids);
        assert_eq!(Value::Null, meta["resolve"]["root"]);
    }

    #[test]
    fn filters_without_resolve_for_no_deps() {
        let mut meta = json!({
            "packages": [
                { "id": "id-hades-a", "name": "xai-hades-a" },
                { "id": "id-other", "name": "other-service" }
            ],
            "workspace_members": ["id-hades-a", "id-other"],
            "resolve": null,
            "workspace_root": "/repo",
            "version": 1
        });

        let prefixes = vec!["xai-hades".to_owned()];
        let stats = filter_metadata_json(&mut meta, &prefixes).unwrap();

        assert_eq!(2, stats.members_before);
        assert_eq!(1, stats.members_after);
        assert_eq!(2, stats.packages_before);
        assert_eq!(1, stats.packages_after);
        assert_eq!(0, stats.nodes_before);
        assert_eq!(0, stats.nodes_after);
        assert_eq!(json!(["id-hades-a"]), meta["workspace_members"]);
    }
}
