//! the aliases git and gh keep in their own config, read from the files

use std::path::{Path, PathBuf};

use compcore_spec::Spec;

use crate::{dynamic, parse};

// as deep as git follows includes
const MAX_INCLUDES: usize = 10;

/// name and value of each alias `command` has, the ones that win last
pub fn aliases(command: &str, cwd: &Path, home: Option<&Path>) -> Vec<(String, String)> {
    match command {
        "git" => git(cwd, home),
        "gh" => home
            .and_then(|home| std::fs::read_to_string(home.join(".config/gh/config.yml")).ok())
            .map(|text| gh(&text))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// `args` with an alias in the place of the subcommand replaced by its value. a subcommand
/// wins over an alias with its name, and aliases that run the shell stay as they are
pub fn expand(args: &[String], aliases: &[(String, String)], spec: &Spec) -> Vec<String> {
    let mut args = args.to_vec();
    let Some(ix) = subcommand_position(&args).filter(|ix| *ix < args.len()) else {
        return args;
    };
    let mut seen = Vec::new();
    while let Some(word) = args.get(ix).cloned()
        && !spec.subcommands.iter().any(|sub| sub.name.contains(&word))
        && !seen.contains(&word)
        && let Some((_, value)) = aliases.iter().rev().find(|(name, _)| *name == word)
        && !value.starts_with('!')
    {
        let line: Vec<char> = value.chars().chain([' ']).collect();
        // gh puts arguments in place of $1
        let words = parse::parse(&line).words.into_iter();
        args.splice(ix..=ix, words.filter(|word| !word.starts_with('$')));
        seen.push(word);
    }
    args
}

/// where the subcommand is or would come next, past the options before it. none when an
/// option still waits for its value
pub fn subcommand_position(args: &[String]) -> Option<usize> {
    let mut ix = 0;
    while let Some(word) = args.get(ix).filter(|word| word.starts_with('-')) {
        // git's options that take the next word
        ix += match word.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => 2,
            _ => 1,
        };
    }
    (ix <= args.len()).then_some(ix)
}

fn git(cwd: &Path, home: Option<&Path>) -> Vec<(String, String)> {
    let mut configs = vec![PathBuf::from("/etc/gitconfig")];
    if let Some(home) = home {
        configs.push(home.join(".config/git/config"));
        configs.push(home.join(".gitconfig"));
    }
    if let Some(dir) = dynamic::git_dir(cwd) {
        configs.push(dir.join("config"));
    }
    let mut aliases = Vec::new();
    for config in configs {
        read_git_config(&config, home, &mut Vec::new(), &mut aliases);
    }
    aliases
}

fn read_git_config(
    path: &Path,
    home: Option<&Path>,
    open: &mut Vec<PathBuf>,
    aliases: &mut Vec<(String, String)>,
) {
    // configs may include each other, or themselves
    if open.len() > MAX_INCLUDES || open.iter().any(|config| config == path) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    open.push(path.to_path_buf());
    let mut section = String::new();
    // a backslash at the end of a line continues it
    for line in text.replace("\\\n", "").lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            section = header.split(']').next().unwrap_or("").to_lowercase();
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let (name, value) = (name.trim(), git_value(value.trim()));
        match section.as_str() {
            "alias" if !name.starts_with(['#', ';']) => aliases.push((name.to_string(), value)),
            "include" if name.eq_ignore_ascii_case("path") => {
                let included = match (value.strip_prefix("~/"), home) {
                    (Some(rest), Some(home)) => home.join(rest),
                    _ => path.parent().unwrap_or(Path::new("/")).join(&value),
                };
                read_git_config(&included, home, open, aliases);
            }
            _ => {}
        }
    }
    open.pop();
}

/// a value without its quotes, escapes and comment
fn git_value(raw: &str) -> String {
    let mut value = String::new();
    let mut quoted = false;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => value.extend(chars.next()),
            '"' => quoted = !quoted,
            '#' | ';' if !quoted => break,
            _ => value.push(c),
        }
    }
    value.trim_end().to_string()
}

/// the `aliases:` map of gh's config, one `name: value` per line
fn gh(text: &str) -> Vec<(String, String)> {
    text.lines()
        .skip_while(|line| line.trim_end() != "aliases:")
        .skip(1)
        .take_while(|line| line.starts_with([' ', '#']) || line.is_empty())
        .filter_map(|line| line.trim().split_once(": "))
        .filter(|(name, _)| !name.starts_with('#') && !name.contains(' '))
        .map(|(name, value)| {
            let value = value.trim();
            let value = match value.chars().next() {
                Some(quote @ ('\'' | '"')) if value.len() > 1 && value.ends_with(quote) => {
                    &value[1..value.len() - 1]
                }
                // a block of lines is a shell script
                Some('|' | '>') => "!shell script",
                _ => value,
            };
            (name.to_string(), value.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    fn pairs(aliases: &[(String, String)]) -> Vec<(&str, &str)> {
        aliases
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }

    #[test]
    fn git_aliases_come_from_the_configs_and_their_includes() {
        let dir = std::env::temp_dir().join(format!("compcore-aliases-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
        std::fs::write(
            dir.join(".gitconfig"),
            "[user]\n\tname = x\n[alias]\n\tco = checkout # switch\n\t# no = comment\n\
             \tlg = \"log --format='%h; %s'\"\n\tst = status \\\n -sb\n\tsh = !git status\n\
             [include]\n\tpath = more\n\tpath = ~/.gitconfig\n",
        )
        .unwrap();
        std::fs::write(dir.join("more"), "[alias]\nbr = branch\n").unwrap();
        std::fs::write(dir.join("repo/.git/config"), "[alias]\n\tco = commit\n").unwrap();
        let found = aliases("git", &dir.join("repo"), Some(&dir));
        let found = pairs(&found);
        for pair in [
            ("lg", "log --format='%h; %s'"),
            ("st", "status  -sb"),
            ("sh", "!git status"),
            ("br", "branch"),
        ] {
            assert!(found.contains(&pair), "{pair:?} in {found:?}");
        }
        assert!(!found.iter().any(|(name, _)| name.contains("no")));
        // the repository's own comes last and wins
        assert_eq!(found.last(), Some(&("co", "commit")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn gh_aliases_come_from_its_yaml() {
        let text = "version: 1\naliases:\n    co: pr checkout\n    bugs: 'issue list --label=bug'\n    \
                    x: |-\n        !gh pr list\neditor: vim\n";
        assert_eq!(
            pairs(&gh(text)),
            [
                ("co", "pr checkout"),
                ("bugs", "issue list --label=bug"),
                ("x", "!shell script")
            ]
        );
    }

    #[test]
    fn the_subcommand_is_expanded() {
        let spec: Spec = compcore_spec::parse(
            r#"{"name":"git","subcommands":[{"name":"checkout"},{"name":"log"}]}"#,
        )
        .unwrap();
        let aliases: Vec<(String, String)> = [
            ("co", "checkout"),
            ("c", "co -q"),
            ("log", "co"),
            ("sh", "!ls"),
            ("a", "a"),
            ("v", "pr view $1 --web"),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .to_vec();
        let expand = |line: &str| super::expand(&words(line), &aliases, &spec).join(" ");
        assert_eq!(expand("co main"), "checkout main");
        assert_eq!(expand("-C dir c x"), "-C dir checkout -q x");
        assert_eq!(expand("log"), "log");
        assert_eq!(expand("sh"), "sh");
        assert_eq!(expand("a"), "a");
        assert_eq!(expand("v"), "pr view --web");
        assert_eq!(expand("checkout co"), "checkout co");
        assert_eq!(expand("-C"), "-C");
    }
}
