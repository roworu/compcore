//! shell completion: what could go at the cursor of a command line, from specs of known
//! commands, programs in PATH and files on disk. a command with no spec is asked for its own
//! help or man page once, see `probe`, docker or podman list their objects, see `dynamic`, and
//! ssh lists remote folders, see `remote`; nothing else is run, and the engine knows nothing
//! about the ui

mod dynamic;
mod packages;
mod parse;
mod probe;
mod remote;
pub mod serve;
mod session;
mod sources;
pub mod spec;
mod tool_aliases;

use std::path::{Path, PathBuf};

pub use session::Session;
pub use spec::Specs;

use compcore_spec::pack::{self, Packed};
use parse::LineContext;
use spec::{Arg, Opt, Spec, Suggestion};

/// the most candidates one completion gives, the best ones
const MAX_CANDIDATES: usize = 200;

/// commands that run the command after them
const WRAPPERS: &[&str] = &[
    "builtin", "command", "doas", "env", "exec", "nice", "nohup", "sudo", "time", "watch", "xargs",
];

// priority of specs that set none, as in fig
const DEFAULT_PRIORITY: u8 = 50;

/// what a candidate is, listed in this order when they match equally well
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Subcommand,
    Suggestion,
    Option,
    Command,
    Folder,
    File,
}

impl Kind {
    /// lowercase name, as frontends receive it
    pub fn name(self) -> &'static str {
        match self {
            Kind::Subcommand => "subcommand",
            Kind::Suggestion => "suggestion",
            Kind::Option => "option",
            Kind::Command => "command",
            Kind::Folder => "folder",
            Kind::File => "file",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// shown in the list
    pub label: String,
    /// typed in place of the word, quoted for the shell
    pub insert: String,
    pub description: Option<String>,
    pub kind: Kind,
    /// how well it matches, lower is better
    score: u8,
    /// how much it was used here, see `Session::usage`
    usage: f64,
    priority: u8,
    /// order of the section it belongs to, like in a makefile
    group: usize,
}

/// a command line and where it is typed
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub buffer: String,
    /// in chars
    pub cursor: usize,
    pub cwd: PathBuf,
    /// PATH of the shell
    pub path_var: String,
    pub home: Option<PathBuf>,
    /// run `cmd --help` or `man cmd` for commands no spec knows, see `probe`, and let ssh list
    /// the folders of `host:path` arguments, see `remote`
    pub probe_help: bool,
}

/// candidates for the word at the cursor, which they replace
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completions {
    /// char range of the typed word in the buffer
    pub start: usize,
    pub end: usize,
    /// the typed word as it is in the buffer, with its quotes
    pub typed: String,
    /// best first
    pub candidates: Vec<Candidate>,
}

/// candidates for the word the cursor is at the end of
pub fn complete(request: &Request, specs: &Specs) -> Completions {
    complete_with(request, &Session::default(), specs)
}

/// the same, with what the frontend told about its shell
pub fn complete_with(request: &Request, session: &Session, specs: &Specs) -> Completions {
    let chars: Vec<char> = request.buffer.chars().collect();
    let cursor = request.cursor.min(chars.len());
    let mut context = parse::parse(&chars[..cursor]);
    context.words = session.expand(context.words);
    let mut found = Found {
        query: &context.prefix,
        candidates: Vec::new(),
    };
    if let Some(at) = context.variable {
        context.start = at;
        let name: String = chars[at + 1..cursor].iter().collect();
        found.query = name.trim_start_matches('{');
        add_variables(&mut found, session, name.starts_with('{'));
        return completions(found, &context, &chars, cursor);
    }
    match command_words(&context.words) {
        _ if context.redirect => add_paths(&mut found, &context, request, true),
        // the value of a wrapper's option, like the user of sudo -u
        None => {}
        Some([command, args @ ..]) => {
            let name = Path::new(command)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(command);
            match specs.loaded(name) {
                Some(loaded) => {
                    let spec = &loaded.spec;
                    let aliases =
                        tool_aliases::aliases(name, &request.cwd, request.home.as_deref());
                    let args = tool_aliases::expand(args, &aliases, spec);
                    let packed = loaded.packed.as_ref();
                    add_from_spec(&mut found, spec, packed, &args, &context, request);
                    add_tool_aliases(&mut found, &aliases, spec, &args, &context);
                }
                None => {
                    // a command typed by its path may not be the one meant, and running
                    // `./configure --help` just because a word was typed is not worth it
                    let probed = match request.probe_help && !name.contains('/') {
                        true => specs.probe(name, &request.path_var, &request.cwd),
                        false => None,
                    };
                    match probed {
                        Some(spec) => {
                            add_from_spec(&mut found, spec.as_ref(), None, args, &context, request)
                        }
                        // files are what most commands take
                        None if !context.prefix.starts_with('-') => {
                            add_paths(&mut found, &context, request, true)
                        }
                        None => {}
                    }
                }
            }
        }
        Some([])
            if context.prefix.contains('/')
                || context.prefix.starts_with('.')
                || context.prefix.starts_with('~') =>
        {
            add_paths(&mut found, &context, request, true)
        }
        Some([]) => add_commands(&mut found, &context, request, session, specs),
    }
    add_usage(&mut found.candidates, &context, request, session);
    completions(found, &context, &chars, cursor)
}

/// the best of what was found, best first
fn completions(found: Found, context: &LineContext, chars: &[char], cursor: usize) -> Completions {
    let mut candidates = found.candidates;
    candidates.sort_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then_with(|| b.usage.total_cmp(&a.usage))
            .then_with(|| {
                (std::cmp::Reverse(a.priority), a.kind, a.group).cmp(&(
                    std::cmp::Reverse(b.priority),
                    b.kind,
                    b.group,
                ))
            })
            .then_with(|| label_order(&a.label, &b.label))
    });
    // two sources may offer the same text with different scores, the best one stays
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|candidate| seen.insert(candidate.insert.clone()));
    candidates.truncate(MAX_CANDIDATES);
    Completions {
        start: context.start,
        end: cursor,
        typed: chars[context.start..cursor].iter().collect(),
        candidates,
    }
}

/// fill in how much each candidate was used after the words before it
fn add_usage(
    candidates: &mut [Candidate],
    context: &LineContext,
    request: &Request,
    session: &Session,
) {
    let Some(words) = command_words(&context.words).filter(|_| !context.redirect) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    let usage = session.usage(words, &request.cwd, now);
    if usage.is_empty() {
        return;
    }
    for candidate in candidates {
        let insert = candidate.insert.trim_end();
        // the history has plain words, an insert is quoted for the shell
        let plain = match insert.contains(['\\', '\'', '"']) || context.quote.is_some() {
            true => {
                let quoted: Vec<char> = insert.chars().collect();
                parse::parse(&quoted).prefix
            }
            false => insert.to_string(),
        };
        let word = match &context.option {
            Some(option) => format!("{option}={plain}"),
            None => plain,
        };
        candidate.usage = usage
            .get(session::usage_key(&word))
            .copied()
            .unwrap_or_default();
    }
}

/// orders labels case-insensitively, and all-digit labels like pids by number
fn label_order(a: &str, b: &str) -> std::cmp::Ordering {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    if digits(a) && digits(b) {
        return (a.len(), a).cmp(&(b.len(), b));
    }
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// options of a wrapper that take the next word as their value, like `sudo -u root`
fn wrapper_values(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "sudo" => &[
            "-u", "-g", "-h", "-p", "-C", "-D", "-R", "-T", "-U", "-r", "-t", "--user", "--group",
            "--host", "--prompt", "--chdir",
        ],
        "doas" => &["-u", "-C"],
        "env" => &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"],
        "nice" => &["-n", "--adjustment"],
        "watch" => &["-n", "--interval"],
        "xargs" => &[
            "-I",
            "-n",
            "-L",
            "-P",
            "-d",
            "-E",
            "-s",
            "-a",
            "--max-args",
            "--max-procs",
            "--delimiter",
            "--arg-file",
        ],
        "time" => &["-f", "-o", "--format", "--output"],
        "exec" => &["-a"],
        _ => &[],
    }
}

/// a variable set for the command after it, like `LANG=C`
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

/// the words from the command on, past variable assignments and wrappers like sudo with
/// their options. none when the typed word is the value of such an option
fn command_words(words: &[String]) -> Option<&[String]> {
    let mut ix = 0;
    let mut wrapper = None;
    while let Some(word) = words.get(ix) {
        if WRAPPERS.contains(&word.as_str()) {
            wrapper = Some(word.as_str());
        } else if let Some(wrapper) = wrapper.filter(|_| word.starts_with('-')) {
            if wrapper_values(wrapper).contains(&word.as_str()) {
                ix += 1;
            }
        } else if !is_assignment(word) {
            break;
        }
        ix += 1;
    }
    words.get(ix..)
}

/// how well `name` matches what was typed, none when it doesn't
pub(crate) fn score(name: &str, query: &str) -> Option<u8> {
    if name.starts_with(query) {
        return Some(0);
    }
    let (name, query) = (name.to_lowercase(), query.to_lowercase());
    if name.starts_with(&query) {
        Some(1)
    } else if query.chars().count() >= 3 && name.contains(&query) {
        Some(2)
    } else if letters_in_order(&name, &query) {
        Some(3)
    } else {
        None
    }
}

/// `chk` in `checkout`. the first letter has to be the first one, or nearly everything would
/// match, and dashes don't count as letters
fn letters_in_order(name: &str, query: &str) -> bool {
    let (name_letters, query_letters) =
        (name.trim_start_matches('-'), query.trim_start_matches('-'));
    let dashes_match = name.len() - name_letters.len() == query.len() - query_letters.len();
    let mut rest = name_letters.chars();
    dashes_match
        && query_letters.chars().count() >= 2
        && name_letters.chars().next() == query_letters.chars().next()
        && query_letters.chars().all(|c| rest.any(|have| have == c))
}

struct Found<'a> {
    query: &'a str,
    candidates: Vec<Candidate>,
}

impl Found<'_> {
    /// add a candidate when one of `names` matches, it shows the best matching one
    fn add(
        &mut self,
        names: &[String],
        insert: impl FnOnce(&str) -> String,
        description: Option<&String>,
        kind: Kind,
        priority: Option<u8>,
        hidden: bool,
    ) -> Option<&mut Candidate> {
        let (score, name) = names
            .iter()
            .filter_map(|name| Some((score(name, self.query)?, name)))
            .min_by_key(|(score, name)| (*score, std::cmp::Reverse(name.len())))?;
        // hidden ones only once typed in full
        if (hidden && name != self.query) || name.chars().any(char::is_control) {
            return None;
        }
        let label = match names {
            [_, _, ..] if kind == Kind::Option => names.join(", "),
            _ => name.clone(),
        };
        self.candidates.push(Candidate {
            label,
            insert: insert(name),
            description: description.cloned(),
            kind,
            score,
            usage: 0.0,
            priority: priority.unwrap_or(DEFAULT_PRIORITY).min(100),
            group: 0,
        });
        self.candidates.last_mut()
    }
}

/// the aliases git and gh have for their subcommands
fn add_tool_aliases(
    found: &mut Found,
    aliases: &[(String, String)],
    spec: &Spec,
    args: &[String],
    context: &LineContext,
) {
    if tool_aliases::subcommand_position(args) != Some(args.len())
        || context.option.is_some()
        || context.prefix.starts_with('-')
    {
        return;
    }
    // the last one of a name wins, and the first candidate of a name stays
    for (name, value) in aliases.iter().rev() {
        if spec.subcommands.iter().any(|sub| sub.name.contains(name)) {
            continue;
        }
        let insert = |name: &str| format!("{} ", sources::escape(name, context.quote, true));
        found.add(
            std::slice::from_ref(name),
            insert,
            Some(value),
            Kind::Subcommand,
            None,
            false,
        );
    }
}

/// names of variables, never their values: these may be secrets
fn add_variables(found: &mut Found, session: &Session, braces: bool) {
    let exported: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .collect();
    // no space after them, what follows may belong to the same word
    let insert = |name: &str| match braces {
        true => format!("${{{name}}}"),
        false => format!("${name}"),
    };
    for (names, description) in [
        (exported.as_slice(), "exported variable"),
        (session.variables(), "shell variable"),
    ] {
        let description = description.to_string();
        for name in names {
            let added = found.add(
                std::slice::from_ref(name),
                insert,
                Some(&description),
                Kind::Suggestion,
                None,
                false,
            );
            if let Some(candidate) = added {
                candidate.label = format!("${name}");
            }
        }
    }
}

fn add_commands(
    found: &mut Found,
    context: &LineContext,
    request: &Request,
    session: &Session,
    specs: &Specs,
) {
    // before the programs: an alias hides the one it is named like
    for (name, value) in session.aliases() {
        let insert = |name: &str| format!("{} ", sources::escape(name, context.quote, true));
        found.add(
            std::slice::from_ref(name),
            insert,
            Some(value),
            Kind::Command,
            None,
            false,
        );
    }
    for name in sources::programs(&request.path_var).iter() {
        // a spec is only parsed for its description once its command matches
        if score(name, found.query).is_none() {
            continue;
        }
        let description = specs
            .loaded(name)
            .and_then(|loaded| loaded.spec.description.as_ref());
        let insert = |name: &str| format!("{} ", sources::escape(name, context.quote, true));
        found.add(
            std::slice::from_ref(name),
            insert,
            description,
            Kind::Command,
            None,
            false,
        );
    }
}

/// files and folders the typed word could be, `files` false keeps folders only
fn add_paths(found: &mut Found, context: &LineContext, request: &Request, files: bool) {
    let typed = &context.prefix;
    // only the name after the last slash is matched, a lone ~ lists home
    let query = match typed.as_str() {
        "~" => "",
        typed => &typed[typed.rfind('/').map_or(0, |ix| ix + 1)..],
    };
    let mut paths = Found {
        query,
        candidates: Vec::new(),
    };
    for entry in sources::entries(typed, &request.cwd, request.home.as_deref()) {
        if !entry.dir && !files {
            continue;
        }
        let (kind, label) = if entry.dir {
            (Kind::Folder, format!("{}/", entry.name))
        } else {
            (Kind::File, entry.name.clone())
        };
        // a folder stays open, so its contents can be completed next
        let insert = |_: &str| match entry.dir {
            true => sources::escape(&format!("{}/", entry.path), context.quote, false),
            false => format!("{} ", sources::escape(&entry.path, context.quote, true)),
        };
        let added = paths.add(
            std::slice::from_ref(&entry.name),
            insert,
            None,
            kind,
            None,
            false,
        );
        if let Some(candidate) = added {
            candidate.label = label;
        }
    }
    found.candidates.append(&mut paths.candidates);
}

/// folders zoxide knows whose last name matches
fn add_zoxide_folders(found: &mut Found, context: &LineContext, request: &Request) {
    let home = request.home.as_deref();
    for (rank, path) in dynamic::zoxide_folders(home).into_iter().enumerate() {
        let Some(name) = Path::new(&path).file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let insert = |_: &str| format!("{} ", sources::escape(&path, context.quote, true));
        let names = [name.to_string()];
        if let Some(candidate) = found.add(&names, insert, None, Kind::Folder, None, false) {
            candidate.group = rank;
            candidate.label = match home.and_then(|home| Path::new(&path).strip_prefix(home).ok()) {
                Some(rest) => format!("~/{}", rest.display()),
                None => path.clone(),
            };
        }
    }
}

/// files on the host of a typed `host:path`
fn add_remote_paths(
    found: &mut Found,
    target: &remote::Target,
    context: &LineContext,
    request: &Request,
) {
    let mut paths = Found {
        query: target.name,
        candidates: Vec::new(),
    };
    for name in remote::entries(target, &request.path_var).iter() {
        if name.starts_with('.') && !target.name.starts_with('.') {
            continue;
        }
        let path = format!("{}:{}{name}", target.host, target.folder);
        // a folder stays open, like a local one
        let (kind, insert) = match name.ends_with('/') {
            true => (Kind::Folder, sources::escape(&path, context.quote, false)),
            false => (
                Kind::File,
                format!("{} ", sources::escape(&path, context.quote, true)),
            ),
        };
        let names = std::slice::from_ref(name);
        paths.add(names, |_| insert, None, kind, None, false);
    }
    found.candidates.append(&mut paths.candidates);
}

/// names of the packages in the manager's local cache, for arguments that take one
fn add_packages(
    found: &mut Found,
    manager: packages::Manager,
    context: &LineContext,
    request: &Request,
) {
    for name in packages::names(manager, &request.path_var).iter() {
        let insert = |name: &str| format!("{} ", sources::escape(name, context.quote, true));
        found.add(
            std::slice::from_ref(name),
            insert,
            None,
            Kind::Suggestion,
            None,
            false,
        );
    }
}

fn add_arg(found: &mut Found, arg: &Arg, context: &LineContext, request: &Request) {
    let insert = |name: &str| format!("{} ", sources::escape(name, context.quote, true));
    for suggestion in &arg.suggestions {
        let (names, description, priority, hidden) = match suggestion {
            Suggestion::Plain(name) => (std::slice::from_ref(name), &arg.description, None, false),
            Suggestion::Full {
                name,
                description,
                priority,
                hidden,
            } => (name.all(), description, *priority, *hidden),
        };
        let kind = Kind::Suggestion;
        found.add(names, insert, description.as_ref(), kind, priority, hidden);
    }
    if arg.template.folders() {
        add_paths(found, context, request, arg.template.files());
    }
    // package managers know the names their cache holds, the specs only know they take one
    if let Some(manager) = arg
        .template
        .packages()
        .and_then(packages::Manager::from_template)
    {
        add_packages(found, manager, context, request);
    }
    if arg.template.all().iter().any(|one| one == "zoxide:folders") {
        add_zoxide_folders(found, context, request);
    }
    if request.probe_help
        && arg.template.all().iter().any(|one| one == "ssh:remotes")
        && let Some(target) = remote::target(&context.prefix)
    {
        add_remote_paths(found, &target, context, request);
    }
    // git refs, make targets, docker objects, hosts, units, processes and accounts, known
    // only from the project or system
    let home = request.home.as_deref();
    for template in arg.template.all() {
        for value in
            dynamic::values(template, &request.cwd, &request.path_var, home).unwrap_or_default()
        {
            // `host:` stays open for the remote path, like a folder
            let insert = |name: &str| match name.ends_with(':') {
                true => sources::escape(name, context.quote, false),
                false => format!("{} ", sources::escape(name, context.quote, true)),
            };
            let names = std::slice::from_ref(&value.name);
            let kind = Kind::Suggestion;
            let added = found.add(names, insert, value.description.as_ref(), kind, None, false);
            if let Some(candidate) = added {
                candidate.group = value.group;
            }
        }
    }
}

/// what goes next after the words typed after the command, by its spec: like fig, the
/// words pick subcommands, options and their arguments, the rest are arguments
fn add_from_spec(
    found: &mut Found,
    spec: &Spec,
    packed: Option<&Packed>,
    words: &[String],
    context: &LineContext,
    request: &Request,
) {
    let mut node: &Spec = spec;
    let mut path = String::new();
    let mut persistent: Vec<&Opt> = spec.options.iter().filter(|o| o.is_persistent).collect();
    let mut used: Vec<&Opt> = Vec::new();
    // arguments of the last option that are still to come, with the index of the next one
    let mut pending: Option<(&Opt, usize)> = None;
    let mut arg_ix = 0;
    let mut options_done = false;
    for word in words {
        if let Some((option, ix)) = pending.take() {
            if ix + 1 < option.args.all().len() {
                pending = Some((option, ix + 1));
            }
            continue;
        }
        if !options_done && word == "--" {
            options_done = true;
            continue;
        }
        if !options_done && word.starts_with('-') && word.len() > 1 {
            let (name, value) = match word.split_once('=') {
                Some((name, _)) => (name, true),
                None => (word.as_str(), false),
            };
            let option = node
                .options
                .iter()
                .chain(persistent.iter().copied())
                .find(|option| option.name.contains(name));
            if let Some(option) = option {
                used.push(option);
                let takes = option
                    .args
                    .all()
                    .first()
                    .is_some_and(|arg| !arg.is_optional);
                if takes && !value {
                    pending = Some((option, 0));
                }
            }
            continue;
        }
        if arg_ix == 0
            && let Some(sub) = node.subcommands.iter().find(|sub| sub.name.contains(word))
        {
            // a big one is only listed there, its own part has the rest
            path = pack::join(&path, sub);
            node = packed.and_then(|packed| packed.part(&path)).unwrap_or(sub);
            persistent.extend(node.options.iter().filter(|o| o.is_persistent));
            continue;
        }
        arg_ix += 1;
    }

    if let Some((option, ix)) = pending {
        if let Some(arg) = option.args.at(ix) {
            add_arg(found, arg, context, request);
        }
        return;
    }
    if let Some(name) = &context.option {
        let option = node
            .options
            .iter()
            .chain(persistent.iter().copied())
            .find(|option| option.name.contains(name));
        if let Some(arg) = option.and_then(|option| option.args.at(0)) {
            add_arg(found, arg, context, request);
        }
        return;
    }
    if !options_done && context.prefix.starts_with('-') {
        let options = node.options.iter().chain(persistent.iter().copied());
        for option in options {
            let given = used.iter().any(|used| std::ptr::eq(*used, option));
            if given && !option.repeatable() {
                continue;
            }
            let insert = |name: &str| format!("{name} ");
            found.add(
                option.name.all(),
                insert,
                option.description.as_ref(),
                Kind::Option,
                option.priority,
                option.hidden,
            );
        }
        return;
    }
    if arg_ix == 0 {
        for sub in &node.subcommands {
            let insert = |name: &str| format!("{} ", sources::escape(name, context.quote, true));
            found.add(
                sub.name.all(),
                insert,
                sub.description.as_ref(),
                Kind::Subcommand,
                sub.priority,
                sub.hidden,
            );
        }
    }
    if let Some(arg) = node.args.at(arg_ix) {
        add_arg(found, arg, context, request);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOL: &str = r#"{
        "name": "tool",
        "description": "a test tool",
        "options": [
            { "name": ["-v", "--verbose"], "description": "say more", "isPersistent": true },
            { "name": "--color", "args": { "suggestions": ["always", "never"] } },
            { "name": "--out", "args": { "template": "folders" } },
            { "name": "--secret", "hidden": true },
        ],
        "subcommands": [
            { "name": ["remove", "rm"], "description": "remove files",
              "args": { "template": "filepaths", "isVariadic": true } },
            { "name": "run", "priority": 80, "options": [{ "name": "--fast" }],
              "args": [{ "suggestions": [{ "name": "first", "description": "1st" }] }, { "suggestions": ["second"] }] },
            { "name": "Rebuild" },
        ],
    }"#;

    /// a folder with "sub dir/" and "file one", with "tool" as the only program in PATH
    fn fixture(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("compcore-complete-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("sub dir/deeper")).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("file one"), "").unwrap();
        std::fs::write(dir.join("sub dir/inner.txt"), "").unwrap();
        let tool = dir.join("bin/tool");
        std::fs::write(&tool, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    fn complete_at(dir: &Path, line: &str, cursor: usize) -> Completions {
        let mut specs = Specs::load(None, None);
        specs.insert("tool", TOOL);
        complete(
            &Request {
                buffer: line.into(),
                cursor,
                cwd: dir.to_path_buf(),
                path_var: dir.join("bin").to_string_lossy().into_owned(),
                home: Some(dir.join("sub dir")),
                probe_help: false,
            },
            &specs,
        )
    }

    /// writes an executable script. a child forked by another test thread while this
    /// process holds the file open for writing would make running it fail with "text file
    /// busy", so a short-lived `sh` writes it instead
    #[cfg(unix)]
    pub(crate) fn write_program(path: &Path, body: &str) {
        use std::io::Write;
        let mut child = std::process::Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn complete_in(dir: &Path, line: &str) -> Completions {
        complete_at(dir, line, line.chars().count())
    }

    fn labels(completions: &Completions) -> Vec<&str> {
        completions
            .candidates
            .iter()
            .map(|c| c.label.as_str())
            .collect()
    }

    fn inserts(completions: &Completions) -> Vec<&str> {
        completions
            .candidates
            .iter()
            .map(|c| c.insert.as_str())
            .collect()
    }

    #[test]
    fn commands_come_first_then_what_their_spec_says() {
        let dir = fixture("spec");
        let completions = complete_in(&dir, "to");
        assert_eq!(labels(&completions), ["tool"]);
        let tool = &completions.candidates[0];
        assert_eq!(tool.insert, "tool ");
        assert_eq!(tool.description.as_deref(), Some("a test tool"));
        assert_eq!((completions.start, completions.end), (0, 2));

        // higher priority first, then by name, case doesn't matter
        let completions = complete_in(&dir, "tool ");
        assert_eq!(labels(&completions), ["run", "Rebuild", "remove"]);
        assert_eq!(completions.start, 5);
        // an alias matches too
        assert_eq!(
            inserts(&complete_in(&dir, "tool r")),
            ["run ", "remove ", "Rebuild "]
        );
        assert_eq!(inserts(&complete_in(&dir, "sudo FOO=1 tool rm")), ["rm "]);
        // options of a wrapper and their values are skipped
        assert_eq!(
            inserts(&complete_in(&dir, "sudo -E -u root tool rm")),
            ["rm "]
        );
        assert_eq!(labels(&complete_in(&dir, "sudo -u to")), Vec::<&str>::new());
        assert_eq!(labels(&complete_in(&dir, "sudo -E to")), ["tool"]);
        // exact case first
        assert_eq!(labels(&complete_in(&dir, "tool Re")), ["Rebuild", "remove"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn options_and_their_arguments() {
        let dir = fixture("options");
        let completions = complete_in(&dir, "tool --");
        // hidden ones only show once typed
        assert_eq!(labels(&completions), ["--color", "--out", "-v, --verbose"]);
        assert_eq!(inserts(&completions)[2], "--verbose ");
        assert_eq!(labels(&complete_in(&dir, "tool --secret")), ["--secret"]);
        // given ones are not offered again, persistent ones reach subcommands
        assert_eq!(
            labels(&complete_in(&dir, "tool run -")),
            ["--fast", "-v, --verbose"]
        );
        assert_eq!(labels(&complete_in(&dir, "tool run -v -")), ["--fast"]);

        assert_eq!(
            labels(&complete_in(&dir, "tool --color ")),
            ["always", "never"]
        );
        assert_eq!(
            labels(&complete_in(&dir, "tool --color=never ")),
            ["run", "Rebuild", "remove"]
        );
        // an option argument is no subcommand
        assert_eq!(
            labels(&complete_in(&dir, "tool --color never ")),
            ["run", "Rebuild", "remove"]
        );
        assert_eq!(
            labels(&complete_in(&dir, "tool --out ")),
            ["bin/", "sub dir/"]
        );
        // the value of --name= completes in place
        let value = complete_in(&dir, "tool --color=n");
        assert_eq!(inserts(&value), ["never "]);
        assert_eq!((value.start, value.end), (13, 14));
        assert_eq!(labels(&complete_in(&dir, "tool --out=s")), ["sub dir/"]);
        assert!(complete_in(&dir, "tool --verbose=").candidates.is_empty());
        // after -- everything is an argument
        assert!(complete_in(&dir, "tool rm -- -").candidates.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn positional_arguments_in_order() {
        let dir = fixture("args");
        let completions = complete_in(&dir, "tool run ");
        assert_eq!(labels(&completions), ["first"]);
        assert_eq!(
            completions.candidates[0].description.as_deref(),
            Some("1st")
        );
        assert_eq!(labels(&complete_in(&dir, "tool run first ")), ["second"]);
        assert!(
            complete_in(&dir, "tool run first second ")
                .candidates
                .is_empty()
        );
        // variadic file arguments go on
        assert_eq!(
            labels(&complete_in(&dir, "tool rm a b ")),
            ["bin/", "sub dir/", "file one"]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn package_managers_complete_packages_from_their_cache() {
        let dir = fixture("packages");
        let names = ["firefox", "firefox-esr", "vim"].map(String::from).to_vec();
        packages::remember(packages::Manager::Pacman, names.clone());
        packages::remember(packages::Manager::Dnf, names);
        let completions = complete_in(&dir, "pacman -S firef");
        assert_eq!(labels(&completions), ["firefox", "firefox-esr"]);
        assert_eq!(inserts(&completions), ["firefox ", "firefox-esr "]);
        assert_eq!(
            labels(&complete_in(&dir, "sudo dnf install firef")),
            ["firefox", "firefox-esr"]
        );
        // arguments that take files and commands of other kinds stay as they were
        assert!(complete_in(&dir, "pacman -U firef").candidates.is_empty());
        assert!(complete_in(&dir, "cat firef").candidates.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn git_and_make_templates_complete_from_the_project() {
        let dir = fixture("dynamic");
        std::fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
        std::fs::write(dir.join(".git/refs/heads/main"), "x\n").unwrap();
        std::fs::write(dir.join(".git/refs/heads/my branch"), "x\n").unwrap();
        std::fs::write(dir.join("Makefile"), "build: ## build it\n\tcc x\n").unwrap();
        let switch = complete_in(&dir, "git switch m");
        assert_eq!(labels(&switch), ["main", "my branch"]);
        assert_eq!(inserts(&switch), ["main ", "my\\ branch "]);
        assert_eq!(switch.candidates[0].description.as_deref(), Some("branch"));
        // a template list keeps its files next to the refs
        let checkout = complete_in(&dir, "git checkout ");
        assert!(labels(&checkout).contains(&"main") && labels(&checkout).contains(&"Makefile"));
        let make = complete_in(&dir, "make b");
        assert_eq!(labels(&make), ["build"]);
        assert_eq!(make.candidates[0].description.as_deref(), Some("build it"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ssh_hosts_complete_and_remotes_stay_open() {
        let dir = fixture("hosts");
        std::fs::create_dir_all(dir.join("sub dir/.ssh")).unwrap();
        std::fs::write(dir.join("sub dir/.ssh/config"), "Host box.lan\n").unwrap();
        assert_eq!(inserts(&complete_in(&dir, "ssh box")), ["box.lan "]);
        // the remote path follows the colon, so no space
        assert_eq!(inserts(&complete_in(&dir, "scp box")), ["box.lan:"]);
        assert_eq!(inserts(&complete_in(&dir, "rsync -a box")), ["box.lan:"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn llama_cpp_tools_complete_their_arguments() {
        let dir = fixture("llama");
        // values common_params lists in braces and brackets
        assert_eq!(
            labels(&complete_in(&dir, "llama-cli --flash-attn ")),
            ["auto", "off", "on"]
        );
        assert_eq!(
            labels(&complete_in(&dir, "llama-cli --cache-type-k ")),
            [
                "bf16", "f16", "f32", "f8_e4m3", "iq4_nl", "q4_0", "q4_1", "q5_0", "q5_1", "q8_0"
            ]
        );
        // FNAME is a file, and the quantize types are its own list
        assert_eq!(
            labels(&complete_in(&dir, "llama-cli -m ")),
            ["bin/", "sub dir/", "file one"]
        );
        assert_eq!(
            inserts(&complete_in(&dir, "llama-quantize in.gguf out.gguf Q4_K")),
            ["Q4_K ", "Q4_K_M ", "Q4_K_S "]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn paths_are_quoted_and_folders_stay_open() {
        let dir = fixture("paths");
        // commands without a spec take files
        let completions = complete_in(&dir, "cat ");
        assert_eq!(labels(&completions), ["bin/", "sub dir/", "file one"]);
        assert_eq!(inserts(&completions), ["bin/", "sub\\ dir/", "file\\ one "]);
        assert_eq!(
            inserts(&complete_in(&dir, "cat sub\\ dir/in")),
            ["sub\\ dir/inner.txt "]
        );
        assert_eq!(inserts(&complete_in(&dir, "cat 'sub")), ["'sub dir/"]);
        assert_eq!(
            inserts(&complete_in(&dir, "cat 'sub dir/i")),
            ["'sub dir/inner.txt' "]
        );
        assert_eq!(inserts(&complete_in(&dir, "cat \"fi")), ["\"file one\" "]);
        assert_eq!(inserts(&complete_in(&dir, "cat ~/de")), ["~/deeper/"]);
        // redirections and paths typed as the command
        assert_eq!(labels(&complete_in(&dir, "tool run > fi")), ["file one"]);
        assert_eq!(labels(&complete_in(&dir, "./bi")), ["bin/"]);
        // cd only takes folders
        assert_eq!(labels(&complete_in(&dir, "cd ")), ["bin/", "sub dir/"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_command_without_a_spec_is_completed_from_its_help() {
        let dir = fixture("probe");
        write_program(
            &dir.join("bin/probe-tool"),
            "#!/bin/sh\nprintf 'Usage: probe-tool [OPTIONS]\\n\\nCommands:\\n  deploy   Deploy things\\n\\nOptions:\\n  --fast   Run fast\\n'\n",
        );
        let at = |line: &str, probe_help: bool| {
            let request = Request {
                buffer: line.into(),
                cursor: line.chars().count(),
                cwd: dir.clone(),
                path_var: dir.join("bin").to_string_lossy().into_owned(),
                home: None,
                probe_help,
            };
            complete(&request, &Specs::load(None, None))
        };
        assert_eq!(labels(&at("probe-tool ", true)), ["deploy"]);
        assert_eq!(labels(&at("probe-tool --f", true)), ["--fast"]);
        // without probing, a command no spec knows only takes files
        assert!(at("probe-tool --f", false).candidates.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn files_match_by_their_letters() {
        let dir = fixture("fuzzy-files");
        assert_eq!(labels(&complete_in(&dir, "cat fone")), ["file one"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_lone_tilde_lists_home() {
        let dir = fixture("tilde");
        assert_eq!(
            inserts(&complete_in(&dir, "~")),
            ["~/deeper/", "~/inner.txt "]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_word_ends_at_the_cursor() {
        let dir = fixture("cursor");
        // typed "tool r|m x", the text after the cursor is left alone
        let completions = complete_at(&dir, "tool rm x", 6);
        assert_eq!((completions.start, completions.end), (5, 6));
        assert_eq!(completions.typed, "r");
        assert_eq!(labels(&completions)[0], "run");
        // a cursor past the end is the end
        assert_eq!(complete_at(&dir, "to", 9).end, 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn aws_services_are_walked_into() {
        let dir = fixture("aws");
        assert!(labels(&complete_in(&dir, "aws ec")).contains(&"ec2"));
        let operations = complete_in(&dir, "aws ec2 describe-inst");
        assert!(labels(&operations).contains(&"describe-instances"));
        assert!(operations.candidates[0].description.is_some());
        let options = complete_in(&dir, "aws ec2 describe-instances --inst");
        assert_eq!(labels(&options), ["--instance-ids"]);
        // options of the aws command itself work after the service too
        let global = complete_in(&dir, "aws ec2 describe-instances --regi");
        assert_eq!(labels(&global), ["--region"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn matches_are_ranked() {
        assert_eq!(score("checkout", "che"), Some(0));
        assert_eq!(score("Checkout", "che"), Some(1));
        assert_eq!(score("git-checkout", "check"), Some(2));
        // short queries only match the start, or everything would match
        assert_eq!(score("ab", "b"), None);
        assert_eq!(score("x", ""), Some(0));
        // letters in order, from the first one on
        assert_eq!(score("checkout", "chk"), Some(3));
        assert_eq!(score("Checkout", "ckt"), Some(3));
        assert_eq!(score("checkout", "kt"), None);
        assert_eq!(score("checkout", "cc"), Some(3));
        assert_eq!(score("checkout", "ccc"), None);
        assert_eq!(score("--color", "--clr"), Some(3));
        // -c is no letter of a long option, nor is a cluster like -cl
        assert_eq!(score("--color", "-c"), None);
        assert_eq!(score("--color", "-cl"), None);
    }

    #[test]
    fn options_with_several_arguments_and_unknown_options() {
        let dir = fixture("option-args");
        let mut specs = Specs::load(None, None);
        specs.insert(
            "pair",
            r#"{
                "name": "pair",
                "options": [{ "name": "--size",
                    "args": [{ "suggestions": ["wide"] }, { "suggestions": ["tall"] }] }],
                "subcommands": [{ "name": "go" }],
            }"#,
        );
        let at = |line: &str| {
            let request = Request {
                buffer: line.into(),
                cursor: line.chars().count(),
                cwd: dir.clone(),
                path_var: dir.join("bin").to_string_lossy().into_owned(),
                home: None,
                probe_help: false,
            };
            let completions = complete(&request, &specs);
            completions
                .candidates
                .iter()
                .map(|c| c.label.clone())
                .collect::<Vec<_>>()
        };
        // each argument of the option is asked for in turn, then the subcommands come back
        assert_eq!(at("pair --size "), ["wide"]);
        assert_eq!(at("pair --size wide "), ["tall"]);
        assert_eq!(at("pair --size wide tall "), ["go"]);
        // an option the spec doesn't know takes no argument, the next word is a subcommand
        assert_eq!(
            labels(&complete_in(&dir, "tool --nope ")),
            ["run", "Rebuild", "remove"]
        );
        assert_eq!(labels(&complete_in(&dir, "tool --nope run ")), ["first"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn aliases_complete_like_what_they_stand_for() {
        let dir = fixture("alias");
        let mut specs = Specs::load(None, None);
        specs.insert("tool", TOOL);
        let mut session = Session::default();
        session.set_aliases([("tr".to_string(), "tool run".to_string())]);
        let at = |line: &str| {
            let request = Request {
                buffer: line.into(),
                cursor: line.len(),
                cwd: dir.clone(),
                path_var: dir.join("bin").to_string_lossy().into_owned(),
                home: None,
                probe_help: false,
            };
            complete_with(&request, &session, &specs)
        };
        let found = at("tr fi");
        assert_eq!(labels(&found), ["first"]);
        // the range is in the typed line, not in the expanded one
        assert_eq!((found.start, found.end), (3, 5));
        let found = at("tr");
        assert_eq!(labels(&found)[0], "tr");
        assert_eq!(found.candidates[0].description.as_deref(), Some("tool run"));
    }

    #[test]
    fn what_was_run_often_comes_first() {
        let dir = fixture("usage");
        let mut specs = Specs::load(None, None);
        specs.insert("tool", TOOL);
        let mut session = Session::default();
        for line in [
            "tool Rebuild",
            "tool Rebuild",
            "tool rm 'sub dir'",
            "tool --color=never",
        ] {
            session.add_history(0, dir.clone(), line);
        }
        let at = |line: &str| {
            let request = Request {
                buffer: line.into(),
                cursor: line.len(),
                cwd: dir.clone(),
                path_var: String::new(),
                home: None,
                probe_help: false,
            };
            complete_with(&request, &session, &specs)
        };
        // run has the higher priority, but was never used
        assert_eq!(labels(&at("tool ")), ["Rebuild", "run", "remove"]);
        // a better match still wins over a used one
        assert_eq!(labels(&at("tool r")), ["run", "remove", "Rebuild"]);
        assert_eq!(labels(&at("tool rm "))[0], "sub dir/");
        assert_eq!(labels(&at("tool --color=")), ["never", "always"]);
    }

    #[test]
    fn variables_complete_by_name() {
        let dir = fixture("variables");
        let mut session = Session::default();
        session.set_variables(["compcore_test_var".to_string(), "PATH".to_string()]);
        let at = |line: &str| {
            let request = Request {
                buffer: line.into(),
                cursor: line.len(),
                cwd: dir.clone(),
                path_var: String::new(),
                home: None,
                probe_help: false,
            };
            complete_with(&request, &session, &Specs::load(None, None))
        };
        let found = at("cat a/$compcore_t");
        assert_eq!(labels(&found), ["$compcore_test_var"]);
        assert_eq!(inserts(&found), ["$compcore_test_var"]);
        // only the variable is replaced, not the word around it
        assert_eq!((found.start, found.typed.as_str()), (6, "$compcore_t"));
        assert_eq!(inserts(&at("cat \"${compcore_t")), ["${compcore_test_var}"]);
        // exported ones are known, and listed once
        let found = at("cat $PATH");
        assert_eq!(labels(&found)[0], "$PATH");
        assert_eq!(
            labels(&found)
                .iter()
                .filter(|name| **name == "$PATH")
                .count(),
            1
        );
        assert_eq!(
            found.candidates[0].description.as_deref(),
            Some("exported variable")
        );
        assert!(at("cat '$PATH").candidates.is_empty());
    }

    #[test]
    fn git_aliases_complete_like_their_subcommand() {
        let dir = fixture("git-aliases");
        let home = dir.join("sub dir");
        std::fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
        std::fs::write(dir.join(".git/refs/heads/topic"), "x").unwrap();
        std::fs::write(home.join(".gitconfig"), "[alias]\nzco = checkout\n").unwrap();
        let found = complete_in(&dir, "git zc");
        assert_eq!(labels(&found), ["zco"]);
        assert_eq!(found.candidates[0].description.as_deref(), Some("checkout"));
        assert!(labels(&complete_in(&dir, "git zco to")).contains(&"topic"));
        // aliases are subcommands, not arguments
        assert!(!labels(&complete_in(&dir, "git checkout zc")).contains(&"zco"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn make_targets_are_grouped_by_section() {
        let dir = fixture("make-groups");
        std::fs::write(
            dir.join("Makefile"),
            "##@ Run\nup:\ndown:\n##@ Build\nall:\n",
        )
        .unwrap();
        assert_eq!(
            labels(&complete_in(&dir, "make "))[..3],
            ["down", "up", "all"]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn remote_paths_complete_for_scp() {
        let dir = fixture("remote-paths");
        write_program(
            &dir.join("bin/ssh"),
            "#!/bin/sh\nprintf 'src/\\nmy notes\\n.hidden\\n'\n",
        );
        let at = |line: &str, probe_help: bool| {
            let request = Request {
                buffer: line.into(),
                cursor: line.len(),
                cwd: dir.clone(),
                path_var: dir.join("bin").to_string_lossy().into_owned(),
                home: None,
                probe_help,
            };
            complete(&request, &Specs::load(None, None))
        };
        // without permission to run programs ssh isn't
        assert!(at("scp scp-test:", false).candidates.is_empty());
        let found = at("scp scp-test:", true);
        assert_eq!(labels(&found), ["src/", "my notes"]);
        assert_eq!(inserts(&found), ["scp-test:src/", r"scp-test:my\ notes "]);
        assert_eq!(labels(&at("rsync -a x scp-test:.h", true)), [".hidden"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn z_completes_folders_of_zoxide() {
        let dir = fixture("zoxide");
        let home = dir.join("sub dir");
        // on macos the database is elsewhere
        let data = home.join(match cfg!(target_os = "macos") {
            true => "Library/Application Support/zoxide",
            false => ".local/share/zoxide",
        });
        std::fs::create_dir_all(&data).unwrap();
        let mut db = 3u32.to_le_bytes().to_vec();
        let known = [dir.join("bin"), home.join("deeper"), dir.join("gone")];
        db.extend((known.len() as u64).to_le_bytes());
        for (ix, path) in known.iter().enumerate() {
            let path = path.to_str().unwrap();
            db.extend((path.len() as u64).to_le_bytes());
            db.extend(path.as_bytes());
            db.extend((ix as f64 + 1.0).to_le_bytes());
            db.extend(0u64.to_le_bytes());
        }
        std::fs::write(data.join("db.zo"), db).unwrap();
        let found = complete_in(&dir, "z ");
        // the best one first, and no folder that is gone
        let bin = dir.join("bin").to_string_lossy().into_owned();
        assert_eq!(labels(&found)[0], "bin/");
        assert!(labels(&found).contains(&"~/deeper"));
        assert!(labels(&found).contains(&bin.as_str()));
        let found = complete_in(&dir, "z dee");
        assert_eq!(labels(&found), ["~/deeper"]);
        assert!(inserts(&found)[0].ends_with(r"/sub\ dir/deeper "));
        std::fs::remove_dir_all(&dir).ok();
    }
}
