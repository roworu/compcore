//! values no spec can list because they live in the user's project or system: git refs and
//! make targets are read from the files that hold them, nothing runs. docker and podman
//! objects come from the program's own listing (`docker image ls --format ...`), bounded like
//! a help probe and kept for a few seconds. ssh hosts, systemd units, processes, users and
//! groups are read from the files and folders that hold them, nothing runs

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use compcore_spec::runner::{self, Limits};

use super::sources;

/// a value and what it is
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    pub name: String,
    pub description: Option<String>,
    /// values of a lower group are listed first
    pub group: usize,
}

impl Value {
    fn new(name: impl Into<String>, description: Option<&str>) -> Value {
        Value {
            name: name.into(),
            description: description.map(str::to_string),
            group: 0,
        }
    }
}

/// values of a `git:`, `make:`, `npm:`, `docker:`, `podman:`, `ssh:`, `systemd:`, `processes:` or
/// `accounts:` template, none for other templates
pub fn values(
    template: &str,
    cwd: &Path,
    path_var: &str,
    home: Option<&Path>,
) -> Option<Vec<Value>> {
    let (source, kind) = template.split_once(':')?;
    let values = match source {
        "git" => Some(git(kind, cwd)),
        "npm" if kind == "scripts" => Some(package_scripts(cwd)),
        "make" if kind == "targets" => Some(make_targets(cwd)),
        "docker" | "podman" => Some(containers(source, kind, path_var).to_vec()),
        "ssh" => Some(ssh(kind, home, Path::new("/etc/ssh"))),
        "systemd" if kind == "units" => Some(systemd_units(&unit_dirs(home))),
        "processes" => Some(processes(kind, Path::new("/proc"))),
        "accounts" => Some(accounts(kind, Path::new("/etc"))),
        _ => None,
    };
    values.map(|values| values.into_iter().map(mark_production).collect())
}

/// starts the description of a production value with `[prod]`: one with `prod` or
/// `production` as a whole part of its name, or with `[prod]` in its description
fn mark_production(mut value: Value) -> Value {
    let named = value
        .name
        .split(|c: char| !c.is_ascii_alphabetic())
        .any(|part| ["prod", "production"].contains(&part.to_ascii_lowercase().as_str()));
    let description = value.description.as_deref().unwrap_or("");
    if named || description.contains("[prod]") {
        let rest = description.replace("[prod]", " ");
        let words: Vec<&str> = std::iter::once("[prod]")
            .chain(rest.split_whitespace())
            .collect();
        value.description = Some(words.join(" "));
    }
    value
}

/// sorted by name, the first of equal names kept
fn sorted(mut values: Vec<Value>) -> Vec<Value> {
    values.sort_by(|a, b| a.name.cmp(&b.name));
    values.dedup_by(|a, b| a.name == b.name);
    values
}

// a config that includes itself must not loop
const MAX_SSH_CONFIGS: usize = 32;

/// hosts of the ssh configs and known_hosts. `remotes` gives `host:`, for scp and rsync
fn ssh(kind: &str, home: Option<&Path>, etc_ssh: &Path) -> Vec<Value> {
    let hosts = ssh_hosts(home, etc_ssh);
    match kind {
        "hosts" => hosts,
        "remotes" => hosts
            .into_iter()
            .map(|host| Value {
                name: format!("{}:", host.name),
                ..host
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn ssh_hosts(home: Option<&Path>, etc_ssh: &Path) -> Vec<Value> {
    let user_ssh = home.map(|home| home.join(".ssh"));
    // each config with the folder its relative includes start at
    let mut configs: Vec<(PathBuf, PathBuf)> = Vec::new();
    if let Some(dir) = &user_ssh {
        configs.push((dir.join("config"), dir.clone()));
    }
    configs.push((etc_ssh.join("ssh_config"), etc_ssh.to_path_buf()));
    let mut hosts = Vec::new();
    let mut ix = 0;
    while let Some((path, base)) = configs.get(ix).cloned()
        && ix < MAX_SSH_CONFIGS
    {
        ix += 1;
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        for line in text.lines() {
            let Some((key, rest)) = line
                .trim()
                .split_once(|c: char| c.is_whitespace() || c == '=')
            else {
                continue;
            };
            match key.to_ascii_lowercase().as_str() {
                // patterns match hosts, they aren't one
                "host" => hosts.extend(
                    rest.split_whitespace()
                        .filter(|name| !name.contains(['*', '?', '!']))
                        .map(|name| Value::new(name, Some("host"))),
                ),
                "include" => {
                    for pattern in rest.split_whitespace() {
                        let found = ssh_include(pattern, &base, home);
                        configs.extend(found.into_iter().map(|path| (path, base.clone())));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(dir) = &user_ssh {
        let text = std::fs::read_to_string(dir.join("known_hosts")).unwrap_or_default();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let first = match fields.next() {
                Some(marker) if marker.starts_with('@') => fields.next(),
                first => first,
            };
            // hashed names (`|1|...`) can't be read back
            let Some(names) = first.filter(|names| !names.starts_with(['|', '#'])) else {
                continue;
            };
            for name in names.split(',') {
                // `[host]:port`
                let name = name
                    .strip_prefix('[')
                    .and_then(|rest| rest.split_once(']'))
                    .map_or(name, |(host, _)| host);
                hosts.push(Value::new(name, Some("known host")));
            }
        }
    }
    sorted(hosts)
}

/// the files an `Include` names, with one `*` in the file name at most
fn ssh_include(pattern: &str, base: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let path = match (pattern.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        (Some(_), None) => return Vec::new(),
        (None, _) => base.join(pattern),
    };
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let Some((head, tail)) = name.split_once('*') else {
        return vec![path];
    };
    let Some(Ok(entries)) = path.parent().map(std::fs::read_dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.len() >= head.len() + tail.len()
                        && name.starts_with(head)
                        && name.ends_with(tail)
                })
        })
        .collect();
    found.sort();
    found
}

const UNIT_TYPES: &[&str] = &[
    "service",
    "socket",
    "target",
    "timer",
    "mount",
    "automount",
    "path",
    "slice",
    "swap",
    "device",
    "scope",
];

/// where systemd looks for system and user units
fn unit_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        "/etc/systemd/system",
        "/run/systemd/system",
        "/usr/local/lib/systemd/system",
        "/usr/lib/systemd/system",
        "/lib/systemd/system",
        "/etc/systemd/user",
        "/usr/lib/systemd/user",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    dirs.extend(home.map(|home| home.join(".config/systemd/user")));
    dirs
}

/// unit files by name, with their type. `.wants` and `.d` folders aren't units
fn systemd_units(dirs: &[PathBuf]) -> Vec<Value> {
    let mut units = Vec::new();
    for entry in dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((_, kind)) = name.rsplit_once('.')
            && UNIT_TYPES.contains(&kind)
        {
            let kind = kind.to_string();
            units.push(Value::new(name, Some(&kind)));
        }
    }
    sorted(units)
}

/// running processes: `pids` with their names, or `names`. kernel threads have no command
/// line and can't be killed, so they are left out
fn processes(kind: &str, proc: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
            let name = std::fs::read_to_string(entry.path().join("comm")).ok()?;
            (!cmdline.is_empty()).then(|| (pid, name.trim().to_string()))
        })
        .collect();
    found.sort_unstable();
    match kind {
        "pids" => found
            .into_iter()
            .map(|(pid, name)| Value::new(pid.to_string(), Some(&name)))
            .collect(),
        "names" => sorted(
            found
                .into_iter()
                .map(|(_, name)| Value::new(name, Some("process")))
                .collect(),
        ),
        _ => Vec::new(),
    }
}

/// `users` from passwd or `groups` from group
fn accounts(kind: &str, etc: &Path) -> Vec<Value> {
    let (file, description) = match kind {
        "users" => ("passwd", "user"),
        "groups" => ("group", "group"),
        _ => return Vec::new(),
    };
    let text = std::fs::read_to_string(etc.join(file)).unwrap_or_default();
    sorted(
        text.lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split(':').next())
            .filter(|name| !name.is_empty())
            .map(|name| Value::new(name, Some(description)))
            .collect(),
    )
}

/// the git folder the repository's refs are in, the common one of a worktree
pub(crate) fn git_dir(cwd: &Path) -> Option<PathBuf> {
    let (top, dot) = cwd
        .ancestors()
        .map(|dir| (dir, dir.join(".git")))
        .find(|(_, dot)| dot.exists())?;
    let git_dir = match dot.is_dir() {
        true => dot,
        // a worktree or submodule has a `gitdir: <path>` file instead
        false => {
            let text = std::fs::read_to_string(&dot).ok()?;
            top.join(text.strip_prefix("gitdir:")?.trim())
        }
    };
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => Some(git_dir.join(text.trim())),
        Err(_) => Some(git_dir),
    }
}

fn git(kind: &str, cwd: &Path) -> Vec<Value> {
    let Some(common) = git_dir(cwd) else {
        return Vec::new();
    };
    let refs = |prefix: &str, description: &str| -> Vec<Value> {
        ref_names(&common, prefix)
            .into_iter()
            .filter(|name| name != "HEAD" && !name.ends_with("/HEAD"))
            .map(|name| Value::new(name, Some(description)))
            .collect()
    };
    match kind {
        "branches" => refs("refs/heads/", "branch"),
        "tags" => refs("refs/tags/", "tag"),
        "remotes" => remotes(&common),
        // the stash is shared by all worktrees, so its log is in the common folder
        "stashes" => stashes(&common),
        "refs" => [
            refs("refs/heads/", "branch"),
            refs("refs/remotes/", "remote branch"),
            refs("refs/tags/", "tag"),
        ]
        .concat(),
        _ => Vec::new(),
    }
}

/// names of the refs under `prefix`, from loose ref files and packed-refs, sorted
fn ref_names(common: &Path, prefix: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut dirs = vec![common.join(prefix)];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if let Ok(name) = path.strip_prefix(common.join(prefix)) {
                names.push(name.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    if let Ok(packed) = std::fs::read_to_string(common.join("packed-refs")) {
        for line in packed.lines() {
            if let Some(name) = line
                .split_once(' ')
                .and_then(|(_, name)| name.strip_prefix(prefix))
            {
                names.push(name.to_string());
            }
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// remotes from `[remote "name"]` sections of the config
fn remotes(common: &Path) -> Vec<Value> {
    let config = std::fs::read_to_string(common.join("config")).unwrap_or_default();
    let mut names: Vec<String> = config
        .lines()
        .filter_map(|line| line.trim().strip_prefix("[remote \"")?.strip_suffix("\"]"))
        .map(str::to_string)
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .map(|name| Value::new(name, Some("remote")))
        .collect()
}

/// `stash@{n}` with its message, newest first. the stash's reflog lists the oldest first
fn stashes(common: &Path) -> Vec<Value> {
    let log = std::fs::read_to_string(common.join("logs/refs/stash")).unwrap_or_default();
    log.lines()
        .rev()
        .enumerate()
        .map(|(ix, line)| {
            let message = line.split_once('\t').map(|(_, message)| message);
            Value::new(format!("stash@{{{ix}}}"), message)
        })
        .collect()
}

/// targets of the makefile in `cwd`, as make picks it. a `## text` after a rule describes it
fn make_targets(cwd: &Path) -> Vec<Value> {
    let Some(text) = ["GNUmakefile", "makefile", "Makefile"]
        .iter()
        .find_map(|name| std::fs::read_to_string(cwd.join(name)).ok())
    else {
        return Vec::new();
    };
    let mut targets: Vec<Value> = Vec::new();
    // the `##@ Title` above the targets, as makefiles with a help target write it
    let mut section = "";
    let mut group = 0;
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("##@") {
            section = title.trim();
            group += 1;
            continue;
        }
        // recipes are indented by a tab
        if line.starts_with('\t') {
            continue;
        }
        let (rule, comment) = line.split_once('#').unwrap_or((line, ""));
        let Some((names, rest)) = rule.split_once(':') else {
            continue;
        };
        // `x := 1`, `x ::= 1` and `x = a:b` are variables
        if rest.starts_with('=') || rest.starts_with(":=") || names.contains('=') {
            continue;
        }
        let description = comment
            .strip_prefix('#')
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let description = match (section, description) {
            ("", description) => description.map(str::to_string),
            (section, None) => Some(section.to_string()),
            (section, Some(text)) => Some(format!("{section}: {text}")),
        };
        for name in names.split_whitespace() {
            // `.PHONY` and friends are special targets, `%.o` a pattern
            let special = name.starts_with('.') || name.contains(['%', '$', '(', ')']);
            if !special && !targets.iter().any(|target| target.name == name) {
                targets.push(Value {
                    group,
                    ..Value::new(name, description.as_deref())
                });
            }
        }
    }
    targets
}

/// the scripts of the nearest `package.json` at or above `cwd`, with what each one runs
fn package_scripts(cwd: &Path) -> Vec<Value> {
    let text = cwd
        .ancestors()
        .find_map(|dir| std::fs::read_to_string(dir.join("package.json")).ok())
        .unwrap_or_default();
    let package: serde_json_lenient::Value =
        serde_json_lenient::from_str(&text).unwrap_or_default();
    let scripts = package
        .get("scripts")
        .and_then(|scripts| scripts.as_object());
    scripts
        .into_iter()
        .flatten()
        .map(|(name, command)| Value::new(name, command.as_str()))
        .collect()
}

/// the folders zoxide knows that still exist, best first
pub fn zoxide_folders(home: Option<&Path>) -> Vec<String> {
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let data = env("_ZO_DATA_DIR")
        .or_else(|| env("XDG_DATA_HOME").map(|dir| dir.join("zoxide")))
        .or_else(|| {
            home.map(|home| match cfg!(target_os = "macos") {
                true => home.join("Library/Application Support/zoxide"),
                false => home.join(".local/share/zoxide"),
            })
        });
    let bytes = data
        .and_then(|dir| std::fs::read(dir.join("db.zo")).ok())
        .unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    let mut folders = parse_zoxide(&bytes, now).unwrap_or_default();
    folders.retain(|folder| Path::new(folder).is_dir());
    folders
}

/// the folders of a zoxide database, best first like zoxide ranks them. none when it isn't
/// version 3: that is a u32 3 and a u64 count, then for each folder its path (a u64 length and
/// the text), its rank as f64 and when it was last used as u64, all little endian
fn parse_zoxide(bytes: &[u8], now: u64) -> Option<Vec<String>> {
    fn take<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
        let (taken, after) = rest.split_first_chunk::<N>()?;
        *rest = after;
        Some(*taken)
    }
    let mut rest = bytes;
    if u32::from_le_bytes(take(&mut rest)?) != 3 {
        return None;
    }
    let count = u64::from_le_bytes(take(&mut rest)?);
    let mut folders = Vec::new();
    for _ in 0..count {
        let len = usize::try_from(u64::from_le_bytes(take(&mut rest)?)).ok()?;
        let (path, after) = rest.split_at_checked(len)?;
        rest = after;
        let rank = f64::from_le_bytes(take(&mut rest)?);
        let used = u64::from_le_bytes(take(&mut rest)?);
        let recent = match now.saturating_sub(used) {
            0..3_600 => 4.0,
            3_600..86_400 => 2.0,
            86_400..604_800 => 0.5,
            _ => 0.25,
        };
        folders.push((rank * recent, String::from_utf8_lossy(path).into_owned()));
    }
    folders.sort_by(|a, b| b.0.total_cmp(&a.0));
    Some(folders.into_iter().map(|(_, path)| path).collect())
}

// a few seconds keep the listing from running on every keystroke while still showing a new
// container soon
const CONTAINERS_TTL: Duration = Duration::from_secs(5);
const CONTAINERS_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(1),
    max_bytes: 1024 * 1024,
};

type Listing = (Instant, Arc<Vec<Value>>);

static LISTINGS: Mutex<Option<HashMap<(String, String), Listing>>> = Mutex::new(None);

/// docker or podman objects of a kind, from the program's own listing
fn containers(program: &str, kind: &str, path_var: &str) -> Arc<Vec<Value>> {
    let key = (program.to_string(), kind.to_string());
    let mut cache = LISTINGS.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some((at, values)) = cache.get(&key)
        && at.elapsed() < CONTAINERS_TTL
    {
        return values.clone();
    }
    let values = Arc::new(list_containers(program, kind, path_var));
    cache.insert(key, (Instant::now(), values.clone()));
    values
}

fn list_containers(program: &str, kind: &str, path_var: &str) -> Vec<Value> {
    let (args, description): (&[&str], &str) = match kind {
        "images" => (
            &["image", "ls", "--format", "{{.Repository}}:{{.Tag}}"],
            "image",
        ),
        "containers" => (&["ps", "--all", "--format", "{{.Names}}"], "container"),
        "volumes" => (&["volume", "ls", "--format", "{{.Name}}"], "volume"),
        "networks" => (&["network", "ls", "--format", "{{.Name}}"], "network"),
        "pods" if program == "podman" => (&["pod", "ps", "--format", "{{.Name}}"], "pod"),
        _ => return Vec::new(),
    };
    let Some(path) = sources::program(program, path_var) else {
        return Vec::new();
    };
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let output = runner::run_stdout(&path, &args, None, CONTAINERS_LIMITS).unwrap_or_default();
    parse_listing(&output, description)
}

/// one name per line, without untagged images and repeats
fn parse_listing(output: &str, description: &str) -> Vec<Value> {
    let mut names: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.contains("<none>"))
        .filter(|name| !name.chars().any(char::is_control))
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .map(|name| Value::new(name, Some(description)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("compcore-dynamic-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(values: &[Value]) -> Vec<&str> {
        values.iter().map(|value| value.name.as_str()).collect()
    }

    #[test]
    fn git_refs_come_from_loose_and_packed_refs() {
        let dir = temp("git");
        let git = dir.join(".git");
        std::fs::create_dir_all(git.join("refs/heads/feature")).unwrap();
        std::fs::create_dir_all(git.join("refs/remotes/origin")).unwrap();
        std::fs::create_dir_all(git.join("logs/refs")).unwrap();
        std::fs::create_dir_all(dir.join("src/deep")).unwrap();
        std::fs::write(git.join("refs/heads/main"), "x\n").unwrap();
        std::fs::write(git.join("refs/heads/feature/a"), "x\n").unwrap();
        std::fs::write(git.join("refs/remotes/origin/HEAD"), "ref: x\n").unwrap();
        std::fs::write(git.join("refs/remotes/origin/main"), "x\n").unwrap();
        std::fs::write(
            git.join("packed-refs"),
            "# pack-refs with: peeled\nabc refs/heads/old\nabc refs/tags/v1\n^def\n",
        )
        .unwrap();
        std::fs::write(
            git.join("config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = x\n[remote \"up\"]\n",
        )
        .unwrap();
        std::fs::write(
            git.join("logs/refs/stash"),
            "a b n <e> 1 +0000\tWIP on main: first\na b n <e> 2 +0000\tOn main: second\n",
        )
        .unwrap();
        // found from a folder inside the repository
        let cwd = dir.join("src/deep");
        assert_eq!(
            names(&git_values("branches", &cwd)),
            ["feature/a", "main", "old"]
        );
        assert_eq!(names(&git_values("tags", &cwd)), ["v1"]);
        assert_eq!(names(&git_values("remotes", &cwd)), ["origin", "up"]);
        assert_eq!(
            names(&git_values("refs", &cwd)),
            ["feature/a", "main", "old", "origin/main", "v1"]
        );
        let stashes = git_values("stashes", &cwd);
        assert_eq!(names(&stashes), ["stash@{0}", "stash@{1}"]);
        assert_eq!(stashes[0].description.as_deref(), Some("On main: second"));
        // a worktree points at its git folder, whose refs are in the common one
        let worktree = dir.join("wt");
        std::fs::create_dir_all(git.join("worktrees/wt")).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(git.join("worktrees/wt/commondir"), "../..\n").unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: ../.git/worktrees/wt\n").unwrap();
        assert_eq!(
            names(&git_values("branches", &worktree)),
            ["feature/a", "main", "old"]
        );
        assert_eq!(
            names(&git_values("stashes", &worktree)),
            ["stash@{0}", "stash@{1}"]
        );
        assert!(git_values("branches", Path::new("/")).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn git_values(kind: &str, cwd: &Path) -> Vec<Value> {
        values(&format!("git:{kind}"), cwd, "", None).unwrap()
    }

    #[test]
    fn make_targets_skip_variables_patterns_and_special_targets() {
        let dir = temp("make");
        std::fs::write(
            dir.join("Makefile"),
            "CC := gcc\nX = a:b\n.PHONY: all test\nall: build ## build everything\n\
             build test:\n\t@echo a: b\n%.o: %.c\n$(OUT): x\ninstall:: all\n",
        )
        .unwrap();
        let targets = values("make:targets", &dir, "", None).unwrap();
        assert_eq!(names(&targets), ["all", "build", "test", "install"]);
        assert_eq!(targets[0].description.as_deref(), Some("build everything"));
        assert!(
            values("make:targets", &dir.join("none"), "", None)
                .unwrap()
                .is_empty()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn listings_drop_untagged_images() {
        let parsed = parse_listing("b:latest\n<none>:<none>\na:1\n\nb:latest\n", "image");
        assert_eq!(names(&parsed), ["a:1", "b:latest"]);
        assert_eq!(values("other:x", Path::new("/"), "", None), None);
    }

    #[cfg(unix)]
    #[test]
    fn listings_run_the_program_and_fail_soft() {
        let dir = temp("docker");
        crate::tests::write_program(
            &dir.join("podman"),
            "#!/bin/sh\n[ \"$1 $2\" = 'volume ls' ] && echo data\n",
        );
        let path_var = dir.to_string_lossy().into_owned();
        assert_eq!(
            names(&list_containers("podman", "volumes", &path_var)),
            ["data"]
        );
        // a failing listing and an unknown program give nothing
        assert!(list_containers("podman", "images", &path_var).is_empty());
        assert!(list_containers("docker", "volumes", &path_var).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ssh_hosts_come_from_configs_includes_and_known_hosts() {
        let dir = temp("ssh");
        let (home, etc) = (dir.join("home"), dir.join("etc"));
        std::fs::create_dir_all(home.join(".ssh/conf.d")).unwrap();
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(
            home.join(".ssh/config"),
            "Host box web\n  User me\nHost *.lan !x\nInclude conf.d/*.conf\nInclude config\n",
        )
        .unwrap();
        std::fs::write(home.join(".ssh/conf.d/a.conf"), "host=lab\n").unwrap();
        std::fs::write(home.join(".ssh/conf.d/b.txt"), "Host skipped\n").unwrap();
        std::fs::write(etc.join("ssh_config"), "Host sys\n").unwrap();
        std::fs::write(
            home.join(".ssh/known_hosts"),
            "box,10.0.0.1 ssh-ed25519 k\n[git.x]:2222 ssh-rsa k\n|1|ab= ssh-rsa k\n\
             @cert-authority ca ssh-rsa k\n",
        )
        .unwrap();
        let hosts = ssh("hosts", Some(&home), &etc);
        assert_eq!(
            names(&hosts),
            ["10.0.0.1", "box", "ca", "git.x", "lab", "sys", "web"]
        );
        // a config's host wins over the same known host
        assert_eq!(hosts[1].description.as_deref(), Some("host"));
        assert_eq!(names(&ssh("remotes", Some(&home), &etc))[1], "box:");
        assert_eq!(names(&ssh("hosts", None, &etc)), ["sys"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn units_processes_and_accounts_are_read_from_files() {
        let dir = temp("system");
        let units = dir.join("units");
        std::fs::create_dir_all(units.join("multi-user.target.wants")).unwrap();
        std::fs::create_dir_all(units.join("sshd.service.d")).unwrap();
        for name in ["sshd.service", "getty@.service", "backup.timer", "README"] {
            std::fs::write(units.join(name), "").unwrap();
        }
        let found = systemd_units(&[units, dir.join("none")]);
        assert_eq!(
            names(&found),
            ["backup.timer", "getty@.service", "sshd.service"]
        );
        assert_eq!(found[0].description.as_deref(), Some("timer"));

        let proc = dir.join("proc");
        for (pid, comm, cmdline) in [
            ("42", "bash", "bash\0"),
            ("7", "bash", "-bash\0"),
            ("2", "kthreadd", ""),
        ] {
            std::fs::create_dir_all(proc.join(pid)).unwrap();
            std::fs::write(proc.join(pid).join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(proc.join(pid).join("cmdline"), cmdline).unwrap();
        }
        std::fs::create_dir_all(proc.join("self")).unwrap();
        let pids = processes("pids", &proc);
        assert_eq!(names(&pids), ["7", "42"]);
        assert_eq!(pids[0].description.as_deref(), Some("bash"));
        assert_eq!(names(&processes("names", &proc)), ["bash"]);

        std::fs::write(
            dir.join("passwd"),
            "root:x:0:0::/root:/bin/sh\n#c\nme:x:1000:1000::/h:/bin/sh\n",
        )
        .unwrap();
        std::fs::write(dir.join("group"), "wheel:x:10:me\nroot:x:0:\n").unwrap();
        assert_eq!(names(&accounts("users", &dir)), ["me", "root"]);
        assert_eq!(names(&accounts("groups", &dir)), ["root", "wheel"]);
        assert!(accounts("other", &dir).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn scripts_come_from_the_nearest_package_json() {
        let dir = temp("npm");
        std::fs::create_dir_all(dir.join("app/src")).unwrap();
        std::fs::write(dir.join("package.json"), r#"{"scripts":{"root":"x"}}"#).unwrap();
        std::fs::write(
            dir.join("app/package.json"),
            r#"{"name":"app","scripts":{"build":"vite build","test:unit":"vitest"}}"#,
        )
        .unwrap();
        let scripts = values("npm:scripts", &dir.join("app/src"), "", None).unwrap();
        assert_eq!(names(&scripts), ["build", "test:unit"]);
        assert_eq!(scripts[0].description.as_deref(), Some("vite build"));
        std::fs::write(dir.join("app/package.json"), "broken").unwrap();
        assert!(
            values("npm:scripts", &dir.join("app"), "", None)
                .unwrap()
                .is_empty()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn make_targets_keep_their_section() {
        let dir = temp("make-sections");
        std::fs::write(
            dir.join("Makefile"),
            "help: ## show help\n##@ Deploy\nup: ## start it\ndown:\n##@ Build\nall:\n",
        )
        .unwrap();
        let targets = values("make:targets", &dir, "", None).unwrap();
        let found: Vec<_> = targets
            .iter()
            .map(|t| (t.name.as_str(), t.description.as_deref().unwrap(), t.group))
            .collect();
        assert_eq!(
            found,
            [
                ("help", "show help", 0),
                ("up", "Deploy: start it", 1),
                ("down", "Deploy", 1),
                ("all", "Build", 2)
            ]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn zoxide_folders_are_ranked() {
        let mut db = 3u32.to_le_bytes().to_vec();
        db.extend(3u64.to_le_bytes());
        for (path, rank, used) in [
            ("/old", 8.0f64, 0u64),
            ("/new", 3.0, 1_000_000),
            ("/x", 1.0, 0),
        ] {
            db.extend((path.len() as u64).to_le_bytes());
            db.extend(path.as_bytes());
            db.extend(rank.to_le_bytes());
            db.extend(used.to_le_bytes());
        }
        let found = parse_zoxide(&db, 1_000_010).unwrap();
        assert_eq!(found, ["/new", "/old", "/x"]);
        // a cut file and another version are not read
        assert_eq!(parse_zoxide(&db[..db.len() - 1], 0), None);
        db[0] = 4;
        assert_eq!(parse_zoxide(&db, 0), None);
    }

    #[test]
    fn production_values_are_marked() {
        let mark = |name: &str, description: Option<&str>| {
            mark_production(Value::new(name, description)).description
        };
        for name in [
            "prod",
            "db-prod-1",
            "deploy:PRODUCTION",
            "prod2",
            "release/prod",
        ] {
            assert_eq!(mark(name, Some("host")).as_deref(), Some("[prod] host"));
        }
        for name in ["product", "reproduce", "staging"] {
            assert_eq!(mark(name, Some("host")).as_deref(), Some("host"));
        }
        assert_eq!(mark("prod", None).as_deref(), Some("[prod]"));
        // once, and at the start
        assert_eq!(
            mark("up", Some("Deploy: start it [prod]")).as_deref(),
            Some("[prod] Deploy: start it")
        );
    }
}
