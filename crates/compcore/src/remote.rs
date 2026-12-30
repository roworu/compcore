//! files on another host, for the `host:path` arguments of scp and rsync. `ssh` lists the
//! folder, only when it can log in without asking anything

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use compcore_spec::runner::{self, Limits};

use crate::sources;

const LIMITS: Limits = Limits {
    timeout: Duration::from_secs(2),
    max_bytes: 1024 * 1024,
};
const LISTING_TTL: Duration = Duration::from_secs(30);
// a host that can't be reached costs the whole deadline, and repeated failed logins may get
// the user banned from it
const FAILURE_TTL: Duration = Duration::from_secs(5 * 60);

/// never prompts, accepts no new host key, and starts nothing the config may ask for
const OPTIONS: &[&str] = &[
    "BatchMode=yes",
    "StrictHostKeyChecking=yes",
    "ConnectTimeout=2",
    "ConnectionAttempts=1",
    "ClearAllForwardings=yes",
    "ForwardAgent=no",
    "ForwardX11=no",
    "PermitLocalCommand=no",
    "ControlMaster=no",
    "RemoteCommand=none",
    "RequestTTY=no",
];

/// a typed `[user@]host:folder/name`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target<'a> {
    pub host: &'a str,
    /// up to the last slash, empty for the home folder
    pub folder: &'a str,
    pub name: &'a str,
}

/// the remote path in `typed`, none when it is a local one
pub fn target(typed: &str) -> Option<Target<'_>> {
    let (host, path) = typed.split_once(':')?;
    // a dash would make it an option of ssh, and other characters are in no host name
    let valid = !host.is_empty()
        && !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'));
    let (folder, name) = path.split_at(path.rfind('/').map_or(0, |ix| ix + 1));
    valid.then_some(Target { host, folder, name })
}

type Listing = (Instant, Arc<Vec<String>>);

#[derive(Default)]
struct Cache {
    /// by host and folder
    listings: HashMap<(String, String), Listing>,
    /// hosts that couldn't be asked
    failures: HashMap<String, Instant>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// names in the folder of `target`, folders end in a slash. empty when the host can't be
/// asked, which isn't tried again for some minutes
pub fn entries(target: &Target, path_var: &str) -> Arc<Vec<String>> {
    let key = (target.host.to_string(), target.folder.to_string());
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(Cache::default);
    if let Some((at, names)) = cache.listings.get(&key)
        && at.elapsed() < LISTING_TTL
    {
        return names.clone();
    }
    let failed = cache.failures.get(target.host);
    if failed.is_some_and(|at| at.elapsed() < FAILURE_TTL) {
        return Arc::default();
    }
    match list(target, path_var) {
        Some(names) => {
            let names = Arc::new(names);
            cache.listings.insert(key, (Instant::now(), names.clone()));
            names
        }
        None => {
            cache
                .failures
                .insert(target.host.to_string(), Instant::now());
            Arc::default()
        }
    }
}

fn list(target: &Target, path_var: &str) -> Option<Vec<String>> {
    let ssh = sources::program("ssh", path_var)?;
    let mut args = vec!["-T".to_string()];
    for option in OPTIONS {
        args.extend(["-o".to_string(), option.to_string()]);
    }
    args.extend(["--".to_string(), target.host.to_string(), command(target)]);
    let text = runner::run_stdout(&ssh, &args, None, LIMITS)?;
    Some(text.lines().map(str::to_string).collect())
}

/// what the host runs: a listing of the folder, one name per line
fn command(target: &Target) -> String {
    // a login starts in the home folder, and a quoted ~ would not be expanded
    let folder = match target.folder.strip_prefix("~/").unwrap_or(target.folder) {
        "" => ".",
        folder => folder,
    };
    let quoted = folder.replace('\'', r"'\''");
    // a missing folder is no failure of the host
    format!("ls -1ApL -- '{quoted}' 2>/dev/null || :")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_are_told_from_local_ones() {
        let found = target("me@box.lan:src/li").unwrap();
        assert_eq!(
            (found.host, found.folder, found.name),
            ("me@box.lan", "src/", "li")
        );
        let found = target("box:").unwrap();
        assert_eq!((found.host, found.folder, found.name), ("box", "", ""));
        for local in [
            "src/a",
            "./a:b",
            "-oProxyCommand=x:",
            ":a",
            "a b:c",
            "$(x):",
        ] {
            assert_eq!(target(local), None, "{local}");
        }
    }

    #[test]
    fn the_folder_is_quoted_for_the_remote_shell() {
        let command = |typed| command(&target(typed).unwrap());
        assert_eq!(command("h:a"), "ls -1ApL -- '.' 2>/dev/null || :");
        assert_eq!(command("h:~/x/a"), "ls -1ApL -- 'x/' 2>/dev/null || :");
        assert_eq!(
            command("h:a'; rm $(x)/b"),
            r"ls -1ApL -- 'a'\''; rm $(x)/' 2>/dev/null || :"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_host_is_asked_once_and_left_alone_after_a_failure() {
        let dir = std::env::temp_dir().join(format!("compcore-remote-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::tests::write_program(
            &dir.join("ssh"),
            "#!/bin/sh\necho \"$@\" >> \"$(dirname \"$0\")/calls\"\n\
             case \"$*\" in *' good '*) printf 'src/\\nnotes.txt\\n';; *) exit 255;; esac\n",
        );
        let path_var = dir.to_string_lossy().into_owned();
        let ask = |typed| entries(&target(typed).unwrap(), &path_var);
        assert_eq!(*ask("good:"), ["src/", "notes.txt"]);
        assert_eq!(*ask("good:no"), ["src/", "notes.txt"]);
        assert!(ask("bad:").is_empty());
        assert!(ask("bad:other/").is_empty());
        let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 2, "{calls}");
        assert!(calls.lines().all(|call| call.contains("BatchMode=yes")));
        std::fs::remove_dir_all(&dir).ok();
    }
}
