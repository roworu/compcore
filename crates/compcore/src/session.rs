//! what a frontend knows about its shell and the engine can't see: aliases,
//! variables and the history

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
};

use crate::parse;

/// lines of history that are kept, the newest ones
const MAX_HISTORY: usize = 10_000;

/// the state of the shell a frontend completes for, empty until it is told
#[derive(Clone, Debug, Default)]
pub struct Session {
    aliases: HashMap<String, String>,
    variables: Vec<String>,
    history: VecDeque<Run>,
}

/// a line that was run
#[derive(Clone, Debug)]
struct Run {
    /// unix seconds, 0 when it isn't known
    time: u64,
    cwd: PathBuf,
    /// the words of each command in the line
    commands: Vec<Vec<String>>,
}

impl Session {
    /// replaces the known aliases, pairs of name and value
    pub fn set_aliases(&mut self, aliases: impl IntoIterator<Item = (String, String)>) {
        self.aliases = aliases.into_iter().collect();
    }

    /// replaces the names of the shell's variables. exported ones are known without it
    pub fn set_variables(&mut self, names: impl IntoIterator<Item = String>) {
        self.variables = names.into_iter().collect();
    }

    pub(crate) fn variables(&self) -> &[String] {
        &self.variables
    }

    /// adds a line that was run at `time` (unix seconds, 0 when unknown) in `cwd` (empty when
    /// unknown). it is only kept in memory
    pub fn add_history(&mut self, time: u64, cwd: PathBuf, line: &str) {
        if self.history.len() == MAX_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(Run {
            time,
            cwd,
            commands: parse::commands(line),
        });
    }

    /// how much each word was used right after `words`, a command as it was expanded: often,
    /// recently and most of all in `cwd` or its repository
    pub(crate) fn usage(&self, words: &[String], cwd: &Path, now: u64) -> HashMap<String, f64> {
        let mut usage = HashMap::new();
        if self.history.is_empty() {
            return usage;
        }
        let repository = cwd.ancestors().find(|dir| dir.join(".git").exists());
        for run in &self.history {
            let age = match run.time {
                0 => u64::MAX,
                time => now.saturating_sub(time),
            };
            let recent = match age {
                0..3_600 => 4.0,
                3_600..86_400 => 2.0,
                86_400..604_800 => 1.0,
                _ => 0.5,
            };
            let near = match () {
                _ if run.cwd == cwd => 4.0,
                _ if repository.is_some_and(|top| run.cwd.starts_with(top)) => 2.0,
                _ => 1.0,
            };
            for command in &run.commands {
                let expanded;
                // a command itself is typed as the alias, its arguments follow the real one
                let command = match words.is_empty() || !self.is_alias(command) {
                    true => command,
                    false => {
                        expanded = self.expand(command.clone());
                        &expanded
                    }
                };
                let next = crate::command_words(command)
                    .and_then(|command| command.strip_prefix(words))
                    .and_then(|rest| rest.first());
                if let Some(next) = next {
                    *usage.entry(usage_key(next).to_string()).or_default() += recent * near;
                }
            }
        }
        usage
    }

    fn is_alias(&self, command: &[String]) -> bool {
        command
            .iter()
            .find(|word| !crate::is_assignment(word))
            .is_some_and(|word| self.aliases.contains_key(word))
    }

    pub(crate) fn aliases(&self) -> impl Iterator<Item = (&String, &String)> {
        self.aliases.iter()
    }

    /// `words` with its command replaced by what it is an alias of, like the shell does it
    pub(crate) fn expand(&self, mut words: Vec<String>) -> Vec<String> {
        let mut ix = words
            .iter()
            .take_while(|word| crate::is_assignment(word))
            .count();
        // an alias is not expanded again in its own value, like `alias ls='ls --color'`
        let mut seen = HashSet::new();
        while let Some(word) = words.get(ix)
            && let Some(value) = self.aliases.get(word)
        {
            if !seen.insert(word.clone()) {
                break;
            }
            // the space ends the last word
            let line: Vec<char> = value.chars().chain([' ']).collect();
            let expanded = parse::parse(&line).words;
            let count = expanded.len();
            words.splice(ix..=ix, expanded);
            // after a value that ends in a space the next word may be an alias too
            if value.ends_with([' ', '\t']) {
                ix += count;
                seen.clear();
            }
        }
        words
    }
}

/// a folder is the same with and without its last slash
pub(crate) fn usage_key(word: &str) -> &str {
    match word.strip_suffix('/') {
        Some("") | None => word,
        Some(folder) => folder,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(line: &str) -> String {
        let mut session = Session::default();
        session.set_aliases(
            [
                ("gco", "git checkout"),
                ("g", "git"),
                ("gs", "g status"),
                ("ls", "ls --color"),
                ("a", "b"),
                ("b", "a"),
                ("sudo", "sudo "),
                ("again", "again "),
                ("cl", "clear; git log"),
            ]
            .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        let words = line.split(' ').map(str::to_string).collect();
        session.expand(words).join(" ")
    }

    #[test]
    fn aliases_are_expanded_like_the_shell_does() {
        assert_eq!(expand("gco -b"), "git checkout -b");
        assert_eq!(expand("gs"), "git status");
        assert_eq!(expand("A=1 gco x"), "A=1 git checkout x");
        // only the command is
        assert_eq!(expand("echo gco"), "echo gco");
        assert_eq!(expand("ls x"), "ls --color x");
        assert_eq!(expand("a"), "a");
        // the space at the end of sudo's value makes its next word one as well
        assert_eq!(expand("sudo gco x"), "sudo git checkout x");
        assert_eq!(expand("again again again"), "again again again");
        assert_eq!(expand("cl"), "git log");
    }

    #[test]
    fn usage_counts_often_recent_and_near_words() {
        let dir = std::env::temp_dir().join(format!("compcore-usage-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
        std::fs::create_dir_all(dir.join("repo/sub")).unwrap();
        let now = 10_000_000;
        let mut session = Session::default();
        session.set_aliases([("g".to_string(), "git".to_string())]);
        session.add_history(0, PathBuf::new(), "git push");
        session.add_history(now - 10, dir.clone(), "x && g pull; sudo git push");
        session.add_history(now - 90_000, dir.join("repo"), "git log/");
        let words =
            |line: &str| -> Vec<String> { line.split_whitespace().map(Into::into).collect() };
        let usage = session.usage(&words("git"), &dir.join("repo/sub"), now);
        assert_eq!(usage["push"], 0.5 + 4.0);
        assert_eq!(usage["pull"], 4.0);
        // a day ago, in the same repository
        assert_eq!(usage["log"], 2.0);
        let usage = session.usage(&words("git"), &dir.join("repo"), now);
        assert_eq!(usage["log"], 4.0);
        // the command itself is counted as it was typed
        let usage = session.usage(&[], &dir, now);
        assert_eq!(usage["g"], 16.0);
        assert!(session.usage(&words("git push"), &dir, now).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_the_newest_history_is_kept() {
        let mut session = Session::default();
        for ix in 0..MAX_HISTORY + 1 {
            session.add_history(0, PathBuf::new(), &format!("run {ix}"));
        }
        let usage = session.usage(&["run".to_string()], Path::new("/"), 0);
        assert_eq!(usage.len(), MAX_HISTORY);
        assert!(!usage.contains_key("0"));
    }
}
