//! what a frontend knows about its shell and the engine can't see: aliases

use std::collections::{HashMap, HashSet};

use crate::parse;

/// the state of the shell a frontend completes for, empty until it is told
#[derive(Clone, Debug, Default)]
pub struct Session {
    aliases: HashMap<String, String>,
}

impl Session {
    /// replaces the known aliases, pairs of name and value
    pub fn set_aliases(&mut self, aliases: impl IntoIterator<Item = (String, String)>) {
        self.aliases = aliases.into_iter().collect();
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
}
