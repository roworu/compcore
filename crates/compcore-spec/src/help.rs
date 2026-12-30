//! a program's --help text turned into a completion spec. one parser for every help dialect:
//! the shared shapes are clap/yargs columns, GNU two column rows, apt's `name - description`
//! and llama.cpp's fixed name column, all read by the same layout rules below

use crate::model::{Arg, Args, Names, Opt, Spec, Suggestion, Templates};
use serde_json_lenient::Value;

/// how to read the sections of a help text that doesn't title its command lists plainly
#[derive(Clone, Debug, Default)]
pub struct Hints {
    /// lowercased words a section title must contain, `*` for any section. none means
    /// titles mentioning commands, the shape of clap, cobra and argparse help
    pub sections: Option<Vec<String>>,
}

impl Hints {
    fn is_command_section(&self, section: &str) -> bool {
        let section = section.to_lowercase();
        if [
            "option",
            "description",
            "example",
            "environment",
            "see also",
            "file",
            "author",
            "report",
            "usage",
        ]
        .iter()
        // systemctl's `Unit File Commands` and `Environment Commands` list commands
        .any(|word| section.contains(word))
            && !section.contains("commands")
        {
            return false;
        }
        match &self.sections {
            Some(words) => words
                .iter()
                .any(|word| word == "*" || section.contains(&word.to_lowercase())),
            None => section.contains("command") || section.contains("subcommand"),
        }
    }
}

/// what a program says about itself in its help text
pub fn parse_help(command: &str, help: &str) -> Spec {
    parse_help_with(command, help, &Hints::default())
}

/// `parse_help` with the section hints a recipe gives for an unusual help layout
pub fn parse_help_with(command: &str, help: &str, hints: &Hints) -> Spec {
    parse_help_as(command, help, command, hints)
}

/// `parse_help` for a subcommand's help: the spec is named `name`, while `prefix` is the
/// command path the help prints before its command rows (yargs prints `opencode auth login`)
pub fn parse_help_as(name: &str, help: &str, prefix: &str, hints: &Hints) -> Spec {
    let lines = expand_columns(&strip_ansi(help));
    let mut spec = Spec {
        name: Names::One(name.to_string()),
        description: summary(&lines),
        ..Default::default()
    };
    let mut section = String::new();
    let mut seen_options = std::collections::HashSet::new();
    let mut seen_commands = std::collections::HashSet::new();
    // indent of an argparse row whose choices, the subcommands, are the rows below it
    let mut choices_of: Option<usize> = None;
    let mut ix = 0;
    while ix < lines.len() {
        let line = &lines[ix];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            ix += 1;
            continue;
        }
        if let Some(header) = header_text(line) {
            // pip nests an indented `Subcommands:` with prose rows inside `Description:`
            if !(display_indent(line) > 0 && section.contains("description")) {
                section = header.to_lowercase();
            }
            choices_of = None;
            ix += 1;
            continue;
        }
        if section == "positional arguments" && lists_choices(&lines, ix) {
            choices_of = Some(display_indent(line));
            ix += 1;
            continue;
        }
        choices_of = choices_of.filter(|indent| display_indent(line) > *indent);
        if (hints.is_command_section(&section) || choices_of.is_some())
            && let Some((sub, consumed)) = parse_subcommand(prefix, line, &lines, ix)
        {
            let first = sub.name.all()[0].clone();
            // rm's `rm -- -foo` example and yargs' `opencode [project]` row are not subcommands
            let is_self = prefix.split(' ').next() == Some(first.as_str());
            if !is_self && seen_commands.insert(first) {
                spec.subcommands.push(sub);
            }
            ix += consumed + 1;
            continue;
        }
        if trimmed.starts_with('-')
            && display_indent(line) <= 12
            && let Some((option, consumed)) = parse_option(line, &lines, ix)
        {
            // a text that mentions an option looks like one without a description
            spec.options.retain(|have| {
                let mention = have.description.is_none()
                    && have
                        .name
                        .all()
                        .iter()
                        .all(|name| option.name.contains(name));
                if mention {
                    have.name.all().iter().for_each(|name| {
                        seen_options.remove(name);
                    });
                }
                !mention
            });
            // a name listed before keeps its first meaning
            if let Some(option) = option.without(|name| seen_options.contains(name)) {
                seen_options.extend(option.name.all().to_vec());
                spec.options.push(option);
            }
            ix += consumed + 1;
            continue;
        }
        ix += 1;
    }
    spec.args = positional_args(&lines);
    spec
}

/// what a man page, printed as plain text, says about a command. only its options are read:
/// commands are described in prose too often to tell them apart
pub fn parse_man(command: &str, page: &str) -> Spec {
    let page = strip_overstrike(page);
    let mut spec = parse_help(command, &page);
    spec.subcommands.clear();
    // the page starts with its title, the description is in `name - what it does`
    let name = page.lines().skip_while(|line| line.trim() != "NAME").nth(1);
    spec.description = name
        .and_then(|line| line.split_once(" - "))
        .and_then(|(_, text)| sentence(text));
    spec.args = Args::default();
    spec
}

/// some versions of man print bold as `x\x08x` and underlined as `_\x08x`
fn strip_overstrike(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\x08' => {
                out.pop();
            }
            _ => out.push(c),
        }
    }
    out
}

/// whether the row at `ix` is only the name of an argparse argument, with the subcommands it
/// can be listed one level below:
///
///   positional arguments:
///     TYPE
///       role    Manage a role
fn lists_choices(lines: &[String], ix: usize) -> bool {
    let (indent, _, _, description) = split_row(&lines[ix]);
    let Some(next) = lines.get(ix + 1) else {
        return false;
    };
    let (next_indent, _, _, next_description) = split_row(next);
    description.is_empty() && next_indent == indent + 2 && !next_description.is_empty()
}

/// the positional arguments a help text lists, from an `Arguments:` section or the usage line
fn positional_args(lines: &[String]) -> Args {
    let mut section_args = Vec::new();
    let mut in_arguments = false;
    let mut choices_of: Option<usize> = None;
    let mut has_subcommands = false;
    for (ix, line) in lines.iter().enumerate() {
        if let Some(header) = header_text(line) {
            in_arguments = header.to_lowercase().contains("argument");
            choices_of = None;
            continue;
        }
        if !in_arguments {
            continue;
        }
        let (indent, head, _, description) = split_row(line);
        if indent == 0 {
            continue;
        }
        if lists_choices(lines, ix) {
            choices_of = Some(indent);
            has_subcommands = true;
        }
        if choices_of.is_some_and(|of| indent >= of) {
            continue;
        }
        let Some(name) = head.split_whitespace().next() else {
            continue;
        };
        if name.starts_with('-') {
            continue;
        }
        let mut arg = arg_from(name, name.starts_with('['), name.ends_with("..."));
        arg.description = sentence(&strip_annotations(description));
        section_args.push(arg);
    }
    if !section_args.is_empty() || has_subcommands {
        return Args::Many(section_args);
    }
    let usage = lines
        .iter()
        .find(|line| line.trim().to_lowercase().starts_with("usage:"))
        .and_then(|line| line.split_once(':'));
    Args::Many(usage.map(|(_, rest)| usage_args(rest)).unwrap_or_default())
}

fn usage_args(usage: &str) -> Vec<Arg> {
    let mut words = usage.split_whitespace();
    words.next();
    let mut args = Vec::new();
    for word in words {
        let optional = word.starts_with('[');
        let mut name = word.trim_start_matches(['[', '<', '(', '{']);
        name = name.trim_end_matches([']', '>', ')', '}', ',', ':', '|']);
        let variadic = name.ends_with("...");
        name = name
            .trim_end_matches("...")
            .trim_end_matches([']', '>', ')', '}']);
        let lower = name.to_lowercase();
        if name.is_empty()
            || name.starts_with('-')
            || name.contains('|')
            || matches!(
                lower.as_str(),
                "option" | "options" | "command" | "commands" | "flags" | "args"
            )
            || !name.chars().next().is_some_and(|c| c.is_alphabetic())
        {
            continue;
        }
        args.push(arg_from(name, optional, variadic));
    }
    args
}

/// help printed by tools that underline section headers and color their output
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            // a csi sequence ends at the first letter
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // osc sequences, like the hyperlinks some tools wrap names in, end at bel or st
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // other escapes are a two character sequence
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// a line with two options in columns, like zip's help, split into one option per line
fn expand_columns(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = &close_name_gap(line);
        let bytes = line.as_bytes();
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let mut split = None;
        let mut ix = 0;
        while ix < bytes.len() {
            if bytes[ix] != b' ' {
                ix += 1;
                continue;
            }
            let mut end = ix;
            while end < bytes.len() && bytes[end] == b' ' {
                end += 1;
            }
            if end - ix >= 2
                && end < bytes.len()
                && bytes[end] == b'-'
                && line[..ix].trim_start().starts_with('-')
                // tar's `--null    -T reads names` is one option, described with another
                && (line[..ix].trim().contains("  ") || line[end..].trim().contains("  "))
            {
                split = Some((ix, end));
                break;
            }
            ix = end;
        }
        if let Some((at, end)) = split {
            out.push(line[..at].trim_end().to_string());
            out.push(format!("{}{}", &line[..indent], &line[end..]));
        } else {
            out.push(line.to_string());
        }
    }
    out
}

/// `-t,    --threads N` pads the names of one option into columns, one space is enough
fn close_name_gap(line: &str) -> String {
    if let Some((short, rest)) = line.split_once(",  ")
        && short.trim_start().starts_with('-')
        && !short.trim_start().contains(' ')
        && rest.trim_start().starts_with('-')
    {
        return format!("{short}, {}", rest.trim_start());
    }
    line.to_string()
}

fn display_indent(line: &str) -> usize {
    let trimmed = line.trim_start_matches([' ', '\t']);
    column(&line[..line.len() - trimmed.len()])
}

/// display width of `text`, with tabs at the usual 8 column stops
fn column(text: &str) -> usize {
    let mut column = 0;
    for c in text.chars() {
        match c {
            '\t' => column = (column / 8 + 1) * 8,
            _ => column += 1,
        }
    }
    column
}

/// a section title like `Commands:`, `Global options:` or gh's `CORE COMMANDS`
fn header_text(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if display_indent(line) == 0
        && trimmed.chars().any(char::is_alphabetic)
        && !trimmed.chars().any(char::is_lowercase)
        && trimmed.chars().all(|c| c.is_alphabetic() || c == ' ')
    {
        return Some(trimmed);
    }
    let title = trimmed.strip_suffix(':')?;
    (display_indent(line) <= 4 && !title.starts_with('-') && title.chars().any(char::is_alphabetic))
        .then_some(title.trim())
}

/// the first sentence a help text says about the command itself
fn summary(lines: &[String]) -> Option<String> {
    for line in lines {
        let trimmed = line.trim();
        if header_text(line).is_some() {
            return None;
        }
        if trimmed.is_empty()
            || trimmed.to_lowercase().starts_with("usage")
            || trimmed.starts_with('-')
            || display_indent(line) > 0
        {
            continue;
        }
        if let Some(sentence) = sentence(trimmed) {
            return Some(sentence);
        }
    }
    None
}

/// the name, description and description column of an indented row
fn split_row(line: &str) -> (usize, &str, Option<usize>, &str) {
    let indent = display_indent(line);
    let start = line.len() - line.trim_start_matches([' ', '\t']).len();
    let stripped = &line[start..];
    let bytes = stripped.as_bytes();
    let mut ix = 0;
    while ix < bytes.len() {
        if bytes[ix] == b'\t' {
            return (
                indent,
                stripped[..ix].trim_end(),
                Some(column(&line[..start + ix + 1])),
                stripped[ix..].trim_start_matches([' ', '\t']),
            );
        }
        if bytes[ix] != b' ' {
            ix += 1;
            continue;
        }
        let mut end = ix;
        while end < bytes.len() && bytes[end] == b' ' {
            end += 1;
        }
        if end - ix >= 2 {
            return (
                indent,
                stripped[..ix].trim_end(),
                Some(column(&line[..start + end])),
                &stripped[end..],
            );
        }
        ix = end;
    }
    (indent, stripped.trim_end(), None, "")
}

/// a row's description with the lines that wrap below it, and how many those are
fn continuation(
    lines: &[String],
    ix: usize,
    description: &str,
    description_column: Option<usize>,
    indent: usize,
) -> (String, usize) {
    let mut text = description.to_string();
    let mut consumed = 0;
    for line in &lines[ix + 1..] {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        let line_indent = display_indent(line);
        if header_text(line).is_some() {
            break;
        }
        let wraps = match description_column {
            Some(column) => line_indent >= column,
            None => line_indent > indent && !trimmed.starts_with('-'),
        };
        if !wraps {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(trimmed);
        consumed += 1;
    }
    (text, consumed)
}

fn parse_option(line: &str, lines: &[String], ix: usize) -> Option<(Opt, usize)> {
    let (indent, head, description_column, mut description) = split_row(line);
    let mut head = head.trim().to_string();
    if !head.starts_with('-') {
        return None;
    }
    // the end of a quoted word is prose: `--local, --medium-type' options`
    if head.split_whitespace().any(|word| {
        word.starts_with('-') && word.ends_with('\'') && word.matches('\'').count() == 1
    }) {
        return None;
    }
    // a long argument may leave one space before the description: `--search <regex> search it`
    if description.is_empty()
        && let Some((option, text)) = line.trim().split_once("> ")
        && text.starts_with(|c: char| c.is_ascii_alphabetic())
    {
        head = format!("{option}>");
        description = text;
    }
    // paru puts the argument in a column of its own: `--mode   <mode>   description`
    if let Some((value, rest)) = description
        .strip_prefix('<')
        .and_then(|rest| rest.split_once('>'))
        && !head.contains(['<', '=', '['])
        && !value.contains(' ')
        && (rest.is_empty() || rest.starts_with(' '))
    {
        head = format!("{head} <{value}>");
        description = rest.trim_start();
    }
    let (names, attached, repeatable) = parse_names(&head);
    if names.is_empty() {
        return None;
    }
    let (description, consumed) = continuation(lines, ix, description, description_column, indent);
    let mut option = Opt {
        name: match names.as_slice() {
            [one] => Names::One(one.clone()),
            many => Names::Many(many.to_vec()),
        },
        description: sentence(&strip_annotations(&description)),
        is_repeatable: match repeatable {
            true => Value::Bool(true),
            false => Value::Null,
        },
        ..Default::default()
    };
    let values = choices(&format!("{head} {description}"));
    // kubectl writes a flag's default after it, `--all=false:`, so a bool takes no value
    let default_bool = attached
        .as_ref()
        .is_some_and(|attached| matches!(attached.raw.trim_end_matches(':'), "true" | "false"));
    if let Some(attached) = attached.filter(|_| !default_bool) {
        let mut arg = arg_from(&attached.raw, attached.optional, attached.variadic);
        arg.suggestions = values;
        option.args = Args::One(Box::new(arg));
    } else if !values.is_empty() {
        option.args = Args::One(Box::new(Arg {
            name: Some("value".into()),
            suggestions: values,
            ..Default::default()
        }));
    } else if yargs_takes_value(&description) {
        let long = names
            .iter()
            .find(|name| name.starts_with("--"))
            .unwrap_or(&names[0]);
        option.args = Args::One(Box::new(Arg {
            name: Some(long.trim_start_matches('-').to_string()),
            is_variadic: description.to_lowercase().contains("[array]"),
            ..Default::default()
        }));
    }
    Some((option, consumed))
}

#[derive(Default)]
struct Attached {
    raw: String,
    optional: bool,
    variadic: bool,
}

/// the names of an option and the argument written after them, like
/// `-f, --file=FILE`, `--color[=WHEN]`, `-o <file>` or `-M --machine=NAME`
fn parse_names(head: &str) -> (Vec<String>, Option<Attached>, bool) {
    // `--[no]flag` is two options, `--flag` and `--noflag`
    if let Some(rest) = head.strip_prefix("--[no]") {
        let (mut names, attached, repeatable) = parse_names(&format!("--{rest}"));
        if let Some(name) = names.first().and_then(|name| name.strip_prefix("--")) {
            names.push(format!("--no{name}"));
        }
        return (names, attached, repeatable);
    }
    let chars: Vec<char> = head.chars().collect();
    let mut names = Vec::new();
    let mut attached: Option<Attached> = None;
    let mut repeatable = false;
    let mut ix = 0;
    while ix < chars.len() {
        let next = chars.get(ix + 1).copied();
        let starts_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '?' | '#');
        // a dash inside a word starts no name, like in `none,draft-simple`
        let short = chars[ix] == '-'
            && (ix == 0 || !chars[ix - 1].is_ascii_alphanumeric())
            && (next.is_some_and(starts_name)
                || (next == Some('-') && chars.get(ix + 2).copied().is_some_and(starts_name)));
        if !short {
            ix += 1;
            continue;
        }
        let start = ix;
        ix += match next {
            Some('-') => 2,
            _ => 1,
        };
        while ix < chars.len() && is_name_char(chars[ix]) {
            ix += 1;
        }
        names.push(chars[start..ix].iter().collect());
        if chars.get(ix..ix + 3) == Some(&['.', '.', '.'][..]) {
            repeatable = true;
            ix += 3;
        }
        if chars.get(ix) == Some(&'=') {
            ix += 1;
            let start = ix;
            while ix < chars.len()
                && !chars[ix].is_whitespace()
                && !matches!(chars[ix], ',' | '|' | ']' | '>')
            {
                ix += 1;
            }
            set_attached(&mut attached, chars[start..ix].iter().collect(), false);
            continue;
        }
        // the argument follows the name directly or after spaces, a bare word only after spaces
        let mut next = ix;
        while next < chars.len() && chars[next].is_whitespace() {
            next += 1;
        }
        match chars.get(next).copied() {
            Some('<') => {
                if let Some((end, value)) = delimited(&chars, next, '<', '>') {
                    set_attached(&mut attached, value, false);
                    ix = end;
                }
            }
            Some('[') => {
                if let Some(close) = matching(&chars, next, '[', ']') {
                    let inner: String = chars[next + 1..close].iter().collect();
                    let value = inner.strip_prefix('=').unwrap_or(&inner).to_string();
                    // llama.cpp lists the choices of a needed value as `--fit [on|off]`
                    let optional = next == ix || inner.starts_with('=') || !inner.contains('|');
                    set_attached(&mut attached, value, optional);
                    ix = close + 1;
                }
            }
            Some(c) if next > ix && c != '-' && c != ',' => {
                let mut end = next;
                while end < chars.len()
                    && !chars[end].is_whitespace()
                    && !matches!(chars[end], ',' | '|' | ']' | '>')
                {
                    end += 1;
                }
                let mut value: String = chars[next..end].iter().collect();
                if let Some(stripped) = value.strip_suffix("...") {
                    value = stripped.to_string();
                    if let Some(attached) = &mut attached {
                        attached.variadic = true;
                    }
                }
                set_attached(&mut attached, value, false);
                ix = end;
            }
            _ => {}
        }
    }
    (names, attached, repeatable)
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '?' | '#' | '+' | '-' | '_')
}

fn matching(chars: &[char], at: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0;
    for (ix, c) in chars.iter().enumerate().skip(at) {
        if *c == open {
            depth += 1;
        } else if *c == close {
            depth -= 1;
            if depth == 0 {
                return Some(ix);
            }
        }
    }
    None
}

/// the value between `open` and `close` and where the value ends, including `...`
fn delimited(chars: &[char], at: usize, open: char, close: char) -> Option<(usize, String)> {
    let end = matching(chars, at, open, close)?;
    let mut after = end + 1;
    let mut value: String = chars[at + 1..end].iter().collect();
    if chars.get(after..after + 3) == Some(&['.', '.', '.'][..]) {
        after += 3;
        value.push_str("...");
    }
    Some((after, value))
}

fn set_attached(attached: &mut Option<Attached>, raw: String, optional: bool) {
    let raw = raw.trim();
    if attached.is_none() && !raw.is_empty() {
        *attached = Some(Attached {
            raw: raw.to_string(),
            optional,
            variadic: raw.ends_with("..."),
        });
    }
}

/// an argument from how help writes it, like `FILE`, `[=WHEN]` or `<dir>`
fn arg_from(raw: &str, optional: bool, variadic: bool) -> Arg {
    let raw = raw
        .trim()
        .trim_matches(|c| matches!(c, '[' | ']' | '<' | '>' | '='));
    let variadic = variadic || raw.ends_with("...");
    let name = raw
        .trim_end_matches("...")
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-')))
        .find(|part| !part.is_empty())
        // a default like kubectl's `--chunk-size=500` names nothing
        .filter(|part| !part.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or("value")
        .to_lowercase();
    let template = match is_folder_name(&name) {
        true => Templates::One("folders".into()),
        false if is_file_name(&name) => Templates::One("filepaths".into()),
        false => Templates::default(),
    };
    Arg {
        name: Some(name),
        template,
        is_optional: optional,
        is_variadic: variadic,
        ..Default::default()
    }
}

fn is_folder_name(name: &str) -> bool {
    matches!(name, "dir" | "directory" | "folder" | "dirs")
        || name.ends_with("dir")
        || name.ends_with("directory")
}

fn is_file_name(name: &str) -> bool {
    matches!(
        name,
        "file"
            | "filename"
            | "fname"
            | "file_name"
            | "path"
            | "files"
            | "archive"
            | "config"
            | "configfile"
            | "log"
            | "logfile"
            | "source"
            | "src"
            | "dest"
            | "destination"
            | "dst"
            | "target"
    ) || name.ends_with("_file")
        || name.ends_with("file")
}

/// yargs sort of help lists the type of an option's value in brackets
fn yargs_takes_value(description: &str) -> bool {
    let lower = description.to_lowercase();
    ["[string]", "[number]", "[array]"]
        .iter()
        .any(|kind| lower.contains(kind))
}

/// fixed values an option or argument can take, from the ways help lists them
fn choices(text: &str) -> Vec<Suggestion> {
    // ascii lowercasing keeps byte offsets, so the rest can be taken from the original
    let lower = text.to_ascii_lowercase();
    for label in ["possible values:", "allowed values:", "choices:"] {
        let Some(at) = lower.find(label) else {
            continue;
        };
        let rest = &text[at + label.len()..];
        let rest = rest.split(']').next().unwrap_or(rest);
        let values = split_values(rest);
        if !values.is_empty() {
            return values;
        }
    }
    let chars: Vec<char> = text.chars().collect();
    for (open, close) in [('<', '>'), ('{', '}'), ('[', ']')] {
        let Some(start) = chars.iter().position(|c| *c == open) else {
            continue;
        };
        let Some(end) = matching(&chars, start, open, close) else {
            continue;
        };
        let inner: String = chars[start + 1..end].iter().collect();
        if !(inner.contains('|') || (open == '{' && inner.contains(','))) {
            continue;
        }
        let values = split_values(&inner);
        if values.len() > 1 {
            return values;
        }
    }
    Vec::new()
}

fn split_values(text: &str) -> Vec<Suggestion> {
    text.split([',', '|'])
        // the last one may be followed by `(default: f16)`
        .map(|value| value.split_once(" (").map_or(value, |(value, _)| value))
        .map(|value| {
            value
                .trim()
                .trim_matches(['"', '\'', ' ', '[', ']', '{', '}', '<', '>', '(', ')'])
        })
        // a quote left inside is of a json example, no list of values
        .filter(|value| {
            !value.is_empty() && !value.contains('"') && !value.chars().any(char::is_control)
        })
        .map(|value| Suggestion::Plain(value.to_string()))
        .collect()
}

/// remove what help adds for humans, like defaults and env var names, keeping the sentence
fn strip_annotations(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut ix = 0;
    while ix < chars.len() {
        let (open, close) = match chars[ix] {
            '[' => ('[', ']'),
            '(' => ('(', ')'),
            _ => {
                out.push(chars[ix]);
                ix += 1;
                continue;
            }
        };
        let Some(end) = matching(&chars, ix, open, close) else {
            out.push(chars[ix]);
            ix += 1;
            continue;
        };
        let inner: String = chars[ix + 1..end].iter().collect();
        let key = inner
            .trim()
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .to_lowercase();
        let drop = matches!(
            key.as_str(),
            "env"
                | "default"
                | "possible values"
                | "allowed values"
                | "choices"
                | "values"
                | "string"
                | "number"
                | "array"
                | "boolean"
                | "required"
                | "optional"
                | "aliases"
        );
        if !drop {
            out.extend(&chars[ix..=end]);
        }
        ix = end + 1;
    }
    out
}

/// the first sentence of a description, short enough to show next to a candidate
fn sentence(text: &str) -> Option<String> {
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text = text
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | ':' | ';' | ','))
        // cmake writes `-S <dir> = What it does`
        .trim_start_matches("= ")
        .to_string();
    if text.starts_with('(') && text.ends_with(')') && text.len() > 1 {
        text = text[1..text.len() - 1].to_string();
    }
    if text.is_empty() || text.starts_with('<') {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut end = chars.len();
    for (ix, c) in chars.iter().enumerate() {
        let next = chars.get(ix + 1).copied();
        let next_word = chars[ix + 1..].iter().find(|c| !c.is_whitespace()).copied();
        if matches!(c, '!' | '?') && next.is_none_or(char::is_whitespace) {
            end = ix + 1;
            break;
        }
        if *c == '.'
            && next.is_some_and(char::is_whitespace)
            && next_word.is_some_and(|c| c.is_uppercase())
        {
            end = ix + 1;
            break;
        }
        if *c == ';' && next.is_some_and(char::is_whitespace) {
            end = ix;
            break;
        }
    }
    let mut out: String = chars[..end]
        .iter()
        .collect::<String>()
        .trim_end_matches([' ', '.', ',', ';', ':'])
        .to_string();
    if out.is_empty() {
        return None;
    }
    let mut first = out.chars();
    if let Some(c) = first.next() {
        out = c.to_uppercase().collect::<String>() + first.as_str();
    }
    Some(out)
}

/// a command row of a section, with the number of lines it used
fn parse_subcommand(
    command: &str,
    line: &str,
    lines: &[String],
    ix: usize,
) -> Option<(Spec, usize)> {
    let (indent, head, description_column, description) = split_row(line);
    if !(1..=8).contains(&indent) {
        return None;
    }
    let head = head.trim();
    // yargs prefixes command rows with the program name, but a command may share that name
    let head = match head
        .strip_prefix(command)
        .and_then(|rest| rest.strip_prefix(' '))
    {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_lowercase()) => rest,
        _ => head,
    };
    // apk continues its usage line with `or: apk info -W FILE`
    if head.starts_with('-') || head.starts_with("or:") {
        return None;
    }
    // apt writes "install - Install packages" with single spaces
    let (head, description, description_column) = match description.is_empty() {
        true => match head.split_once(" - ") {
            Some((name, rest)) => (name.trim(), rest.trim(), None),
            None => (head, "", description_column),
        },
        false => (head, description, description_column),
    };
    let mut names = command_names(head)?;
    let (description, consumed) = continuation(lines, ix, description, description_column, indent);
    // yargs and clap print a command's other names as `[aliases: auth]`
    if let Some((_, rest)) = description.split_once("[aliases: ")
        && let Some((list, _)) = rest.split_once(']')
    {
        for alias in list.split(',').map(str::trim) {
            if !alias.is_empty() && !names.iter().any(|name| name == alias) {
                names.push(alias.to_string());
            }
        }
    }
    let sub = Spec {
        name: match names.as_slice() {
            [one] => Names::One(one.clone()),
            many => Names::Many(many.to_vec()),
        },
        description: sentence(&strip_annotations(&description)),
        ..Default::default()
    };
    Some((sub, consumed))
}

/// `name`, `name, alias` and `name ARGS` rows, without the arguments
fn command_names(head: &str) -> Option<Vec<String>> {
    let is_name =
        |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-');
    let mut chars = head.char_indices().peekable();
    let first_end = chars
        .find_map(|(ix, c)| (!is_name(c)).then_some(ix))
        .unwrap_or(head.len());
    if first_end == 0 || !head[..first_end].starts_with(|c: char| c.is_ascii_lowercase()) {
        return None;
    }
    let mut names = vec![head[..first_end].to_string()];
    let mut rest = &head[first_end..];
    loop {
        let trimmed = rest.trim_start();
        let Some(after) = trimmed.strip_prefix(',') else {
            break;
        };
        let after = after.trim_start();
        let end = after
            .char_indices()
            .find_map(|(ix, c)| (!is_name(c)).then_some(ix))
            .unwrap_or(after.len());
        if end == 0 {
            break;
        }
        names.push(after[..end].to_string());
        rest = &after[end..];
    }
    Some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Names {
        Names::Many(names.iter().map(|name| name.to_string()).collect())
    }

    #[test]
    fn clap_commands_and_options() {
        let spec = parse_help(
            "tool",
            r#"A fast tool

Usage: tool [OPTIONS] <COMMAND>

Commands:
  run      Run things
           with more lines
  check    Check things

Options:
  -v, --verbose...         Say more
      --color <WHEN>       When to color [possible values: auto, always, never]
      --out <DIR>          Output folder
  -h, --help               Print help
"#,
        );
        assert_eq!(spec.description.as_deref(), Some("A fast tool"));
        assert_eq!(
            spec.subcommands
                .iter()
                .map(|sub| (sub.name.all()[0].as_str(), sub.description.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("run", Some("Run things with more lines")),
                ("check", Some("Check things"))
            ]
        );
        let verbose = &spec.options[0];
        assert_eq!(verbose.name, names(&["-v", "--verbose"]));
        assert!(verbose.repeatable());
        assert_eq!(verbose.description.as_deref(), Some("Say more"));
        let color = &spec.options[1];
        assert_eq!(color.args.at(0).unwrap().name.as_deref(), Some("when"));
        assert_eq!(
            color.args.at(0).unwrap().suggestions,
            [
                Suggestion::Plain("auto".into()),
                Suggestion::Plain("always".into()),
                Suggestion::Plain("never".into())
            ]
        );
        let out = &spec.options[2];
        assert!(out.args.at(0).unwrap().template.folders());
        assert!(!out.args.at(0).unwrap().template.files());
    }

    #[test]
    fn gnu_help_is_read() {
        let spec = parse_help(
            "ls",
            r#"Usage: ls [OPTION]... [FILE]...
List information about the FILEs (the current directory by default).
Sort entries alphabetically if none of -cftuvSUX nor --sort is specified.

  -a, --all                  do not ignore entries starting with .
  -o FILE                    output to FILE
  -f, --file=FILE            read a file
"#,
        );
        assert_eq!(
            spec.description.as_deref(),
            Some("List information about the FILEs (the current directory by default)")
        );
        assert_eq!(spec.options.len(), 3);
        assert_eq!(spec.options[0].name, names(&["-a", "--all"]));
        let output = &spec.options[1];
        assert_eq!(output.args.at(0).unwrap().name.as_deref(), Some("file"));
        assert!(output.args.at(0).unwrap().template.files());
        assert_eq!(
            spec.options[2].args.at(0).unwrap().name.as_deref(),
            Some("file")
        );
        // the usage line gives the file arguments, so a command without a spec still
        // completes paths
        assert_eq!(spec.args.all().len(), 1);
        let files = spec.args.at(0).unwrap();
        assert!(files.template.files());
        assert!(files.is_optional && files.is_variadic);
    }

    #[test]
    fn usage_positionals_are_read() {
        let spec = parse_help(
            "cp",
            "Usage: cp [OPTION]... SOURCE... DEST\n  -r   Copy folders too\n",
        );
        assert_eq!(spec.args.all().len(), 2);
        assert!(spec.args.at(0).unwrap().template.files());
        assert!(spec.args.at(0).unwrap().is_variadic);
        assert!(spec.args.at(1).unwrap().template.files());
    }

    #[test]
    fn apt_and_zypper_command_rows() {
        let apt = parse_help(
            "apt-get",
            r#"Usage: apt-get [options] command

Commands:
  update - Retrieve new lists of packages
  install - Install new packages (pkg is libc6 etc...)
  reinstall - Reinstall packages
"#,
        );
        assert_eq!(
            apt.subcommands
                .iter()
                .map(|sub| (sub.name.all()[0].as_str(), sub.description.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("update", Some("Retrieve new lists of packages")),
                (
                    "install",
                    Some("Install new packages (pkg is libc6 etc...)")
                ),
                ("reinstall", Some("Reinstall packages"))
            ]
        );

        // zypper titles its command groups by topic, so its recipe reads every section
        let zypper = parse_help_with(
            "zypper",
            r#"Repository Management:

  repos, lr   List all defined repositories.
  addrepo     Add a new repository.
"#,
            &Hints {
                sections: Some(vec!["*".into()]),
            },
        );
        assert_eq!(zypper.subcommands[0].name, names(&["repos", "lr"]));
        assert_eq!(zypper.subcommands[1].name, Names::One("addrepo".into()));
    }

    #[test]
    fn capital_section_titles_and_colon_rows() {
        let help = "Work with GitHub.\n\nUSAGE\n  gh <command> [flags]\n\nCORE COMMANDS\n  \
                    auth:        Authenticate gh\n  pr:          Manage pull requests\n\n\
                    FLAGS\n  --help      Show help\n";
        let spec = parse_help("gh", help);
        let subs: Vec<&str> = spec
            .subcommands
            .iter()
            .map(|s| s.name.all()[0].as_str())
            .collect();
        assert_eq!(subs, ["auth", "pr"]);
        assert_eq!(spec.options.len(), 1);
        let spec = parse_help(
            "systemctl",
            "Unit File Commands:\n  enable UNIT...   Enable units\n",
        );
        assert_eq!(spec.subcommands.len(), 1);
    }

    #[test]
    fn kubectl_defaults_are_not_values() {
        let help = "Options:\n    -A, --all-namespaces=false:\n\tIf present, list all\n\n\
                    \x20   --chunk-size=500:\n\tReturn chunks\n\n    -o, --output='':\n\tOutput format\n";
        let spec = parse_help("get", help);
        let arg = |ix: usize| match &spec.options[ix].args {
            Args::One(arg) => arg.name.clone(),
            _ => None,
        };
        assert_eq!(spec.options.len(), 3);
        assert_eq!(arg(0), None);
        assert_eq!(arg(1).as_deref(), Some("value"));
        assert_eq!(arg(2).as_deref(), Some("value"));
    }

    #[test]
    fn two_options_on_one_line() {
        let spec = parse_help(
            "zip",
            r#"  -A              --adjust-sfx    Adjust self-extracting exe.
  -0              --store         Store without compression.
"#,
        );
        assert_eq!(
            spec.options
                .iter()
                .map(|option| option.name.all()[0].clone())
                .collect::<Vec<_>>(),
            ["-A", "--adjust-sfx", "-0", "--store"]
        );
        assert_eq!(
            spec.options[3].description.as_deref(),
            Some("Store without compression")
        );
    }

    #[test]
    fn yargs_options_and_commands() {
        let spec = parse_help(
            "serve",
            r#"Options:
  --port, -p   Port to listen on          [number] [default: 3000]
  --mode       Mode of operation          [string] [choices: "fast", "safe"]
Commands:
  serve watch <file>   Watch a file   [aliases: w]
"#,
        );
        let port = &spec.options[0];
        assert_eq!(port.name, names(&["--port", "-p"]));
        assert_eq!(port.args.at(0).unwrap().name.as_deref(), Some("port"));
        let mode = &spec.options[1];
        assert_eq!(
            mode.args.at(0).unwrap().suggestions,
            [
                Suggestion::Plain("fast".into()),
                Suggestion::Plain("safe".into())
            ]
        );
        assert_eq!(spec.subcommands[0].name, names(&["watch", "w"]));
    }

    #[test]
    fn paru_argument_columns_and_negatable_flags() {
        let spec = parse_help(
            "paru",
            r#"Options:
    --mode       <mode>   Sets where paru looks for targets
    --sortby     <field>
    --[no]color           Colorize the output
    --news                Print news, <none> if none
"#,
        );
        let mode = &spec.options[0];
        assert_eq!(mode.name, Names::One("--mode".into()));
        assert_eq!(mode.args.at(0).unwrap().name.as_deref(), Some("mode"));
        assert_eq!(
            mode.description.as_deref(),
            Some("Sets where paru looks for targets")
        );
        assert!(spec.options[1].args.at(0).is_some());
        assert_eq!(spec.options[2].name, names(&["--color", "--nocolor"]));
        assert!(spec.options[2].args.at(0).is_none());
        // a `<` later in the description is no argument
        assert!(spec.options[3].args.at(0).is_none());
    }

    #[test]
    fn llama_cpp_help_is_read() {
        let spec = parse_help(
            "llama-cli",
            r#"----- common params -----
-m, --model FNAME          model path to load (env: LLAMA_ARG_MODEL)
-ngl, --n-gpu-layers N     number of layers to store in VRAM
--flash-attn [on|off|auto] flash attention (default: auto)
--cache-type-k TYPE        kv cache type (allowed values: f16, q8_0, q4_0)
--type-v TYPE             kv cache type, allowed values: f16, q8_0 (default: f16) (env: X)
"#,
        );
        assert_eq!(spec.options[0].name, names(&["-m", "--model"]));
        assert!(spec.options[0].args.at(0).unwrap().template.files());
        let flash = &spec.options[2];
        assert_eq!(
            flash.args.at(0).unwrap().suggestions,
            [
                Suggestion::Plain("on".into()),
                Suggestion::Plain("off".into()),
                Suggestion::Plain("auto".into())
            ]
        );
        assert!(!flash.args.at(0).unwrap().is_optional);
        assert_eq!(spec.options[3].args.at(0).unwrap().suggestions.len(), 3);
        assert_eq!(
            spec.options[4].args.at(0).unwrap().suggestions,
            [
                Suggestion::Plain("f16".into()),
                Suggestion::Plain("q8_0".into())
            ]
        );
    }

    #[test]
    fn prose_sections_are_not_commands() {
        let spec = parse_help(
            "tool",
            r#"Usage: tool

Commands:
  go   Go somewhere

Author:
  Written by someone.

Exit status:
  0 if OK, 1 if not.
"#,
        );
        assert_eq!(spec.subcommands.len(), 1);
        assert_eq!(spec.subcommands[0].name, Names::One("go".into()));
    }

    #[test]
    fn prose_and_self_rows_are_not_commands() {
        let apk = "Usage: apk add [<OPTIONS>...]\n   or: apk add -W FILE\n\nDescription:\n  apk add adds or updates given \
                   constraints to WORLD and\n  commit changes to disk.\n";
        let hints = Hints {
            sections: Some(vec!["*".into()]),
        };
        assert!(
            parse_help_as("add", apk, "apk add", &hints)
                .subcommands
                .is_empty()
        );
        let pip = "Description:\n  Manage configuration.\n\n  Subcommands:\n\n  - list: List it\n\n  \
                   with the special prefix affecting any command.\n";
        assert!(parse_help("config", pip).subcommands.is_empty());
        let rm = "To remove a file named '-foo', use one of these commands:\n  rm -- -foo\n\n  \
                  rm ./-foo\n";
        assert!(parse_help("rm", rm).subcommands.is_empty());
    }

    #[test]
    fn annotations_do_not_reach_descriptions() {
        let spec = parse_help(
            "tool",
            r#"Options:
  -T, --tabsize COLS   Assume tab stops [env: TABSIZE=] [default: 8]
"#,
        );
        assert_eq!(
            spec.options[0].description.as_deref(),
            Some("Assume tab stops")
        );
        assert_eq!(
            spec.options[0].args.at(0).unwrap().name.as_deref(),
            Some("cols")
        );
    }

    #[test]
    fn descriptions_stop_at_one_sentence() {
        assert_eq!(
            sentence("do the thing. Then more"),
            Some("Do the thing".into())
        );
        assert_eq!(sentence("e.g. this stays"), Some("E.g. this stays".into()));
        assert_eq!(sentence("- nothing"), Some("Nothing".into()));
        assert_eq!(sentence("= Set it"), Some("Set it".into()));
        assert_eq!(sentence("<file>"), None);
        let long = "a".repeat(100);
        assert_eq!(sentence(&long).unwrap().chars().count(), 100);
    }

    #[test]
    fn argparse_lists_subcommands_as_choices_of_an_argument() {
        let help = "usage: tool [-h] TYPE ...

positional arguments:
  TYPE
    role         Manage a role, with a description that
                 wraps.
    collection   Manage a collection.

options:
  -h, --help     show help
";
        let spec = parse_help("tool", help);
        let subs: Vec<&str> = spec
            .subcommands
            .iter()
            .map(|sub| sub.name.all()[0].as_str())
            .collect();
        assert_eq!(subs, ["role", "collection"]);
        assert!(spec.args.all().is_empty());
        assert_eq!(spec.options.len(), 1);

        // a long argument with its description on the next line is no list
        let help =
            "positional arguments:\n  file_name_that_is_long\n                        Filename\n";
        let spec = parse_help("tool", help);
        assert!(spec.subcommands.is_empty());
        assert_eq!(
            spec.args.at(0).unwrap().name.as_deref(),
            Some("file_name_that_is_long")
        );
    }

    #[test]
    fn man_pages_give_options() {
        let page = "TOOL(1)      User Commands      TOOL(1)\n\nN\x08NA\x08AM\x08ME\x08E\n       \
                    tool - do one thing\n\nSYNOPSIS\n       tool [-a] file\n\nCOMMANDS\n       \
                    the commands are  many\n\nOPTIONS\n       -\x08-a\x08a, --all\n              \
                    Show all of\n              them.\n\n       -o file\n              \
                    Write to it.\n\nTOOL(1)\n";
        let spec = parse_man("tool", page);
        assert_eq!(spec.description.as_deref(), Some("Do one thing"));
        assert!(spec.subcommands.is_empty());
        let options: Vec<_> = spec
            .options
            .iter()
            .map(|o| (o.name.all().join(","), o.description.as_deref().unwrap()))
            .collect();
        assert_eq!(
            options,
            [
                ("-a,--all".to_string(), "Show all of them"),
                ("-o".to_string(), "Write to it")
            ]
        );
        assert!(!spec.options[1].args.all().is_empty());
        assert!(!parse_man("tool", "No manual entry for tool\n").usable());
    }

    #[test]
    fn names_in_columns_and_dashes_in_words() {
        let spec = parse_help(
            "tool",
            "Options:\n-t,    --threads N        number of threads\n\
             --type none,draft-simple  kind to use\n\
             -s, --search <regex> search locally-installed packages\n\
             -x                        first\n-x, --extra               second\n",
        );
        let found: Vec<_> = spec
            .options
            .iter()
            .map(|o| (o.name.all().join(" "), o.description.as_deref().unwrap()))
            .collect();
        assert_eq!(
            found,
            [
                ("-t --threads".to_string(), "Number of threads"),
                ("--type".to_string(), "Kind to use"),
                (
                    "-s --search".to_string(),
                    "Search locally-installed packages"
                ),
                ("-x".to_string(), "First"),
                ("--extra".to_string(), "Second"),
            ]
        );
        let mentions = "Options:\n  -E, --eval='EXPR'   print it\n  --null              -T reads \
                        names\n  -T, --from=FILE     get names\n      --glob is used\n  \
                        -g, --glob          match it\n";
        let spec = parse_help("tool", mentions);
        let found: Vec<_> = spec
            .options
            .iter()
            .map(|o| o.name.all().join(" "))
            .collect();
        assert_eq!(found, ["-E --eval", "--null", "-T --from", "-g --glob"]);
        assert!(spec.options[2].args.at(0).unwrap().template.files());
        let prose = "Change the\n--local, --medium-type' options.\n\n-l, --local   Local ones\n";
        let spec = parse_help("tool", prose);
        assert_eq!(spec.options.len(), 1);
        assert_eq!(spec.options[0].name, names(&["-l", "--local"]));
    }

    // made-up help is tidier than what programs print, so theirs is kept in tests/help with the
    // spec it gives. UPDATE_HELP=1 writes the specs again, review their diff
    #[test]
    fn real_help_is_read_as_before() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/help");
        let update = std::env::var_os("UPDATE_HELP").is_some();
        let mut changed = Vec::new();
        let mut count = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|ext| ext != "txt") {
                continue;
            }
            count += 1;
            let name = path.file_stem().unwrap().to_str().unwrap();
            let spec = parse_help(name, &std::fs::read_to_string(&path).unwrap());
            let json = serde_json_lenient::to_string_pretty(&spec).unwrap() + "\n";
            let expected = path.with_extension("json");
            if update {
                std::fs::write(&expected, json).unwrap();
                continue;
            }
            let before = std::fs::read_to_string(&expected).unwrap_or_default();
            if json != before {
                let line = json.lines().zip(before.lines()).position(|(a, b)| a != b);
                changed.push(format!("{name}.json, line {}", line.unwrap_or(0) + 1));
            }
        }
        assert!(count > 0);
        assert!(
            changed.is_empty(),
            "read differently: {changed:#?}\nif that is right, run with UPDATE_HELP=1"
        );
    }
}
