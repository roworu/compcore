//! generates the bundled completion specs from the programs' own help, one gen file per
//! spec. the same parser the app uses at runtime, run inside a container that has the
//! programs installed. see docs/COMPLETIONS.md
//!
//!   compcore-gen --plan [--gens DIR] [--bases PATH] [command...]
//!   compcore-gen --base NAME [--gens DIR] [--out DIR] [command...]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use compcore_spec::{
    Arg, Args, Opt, Spec, Suggestion,
    help::{self, Hints},
    merge_child, pack,
    runner::{self, Limits},
};
use serde::Deserialize;
use serde_json_lenient::Value;

const USAGE: &str = "usage: compcore-gen --plan | --base NAME [options] [command...]
  --plan          print what to run per base: name, image and setup script, tab separated
  --base NAME     generate the specs of the gens on a base
  --gens DIR      defaults to /gens
  --bases PATH    defaults to /gen/bases.json
  --out DIR       defaults to /out";

// a program's help may take its time, a command list of a big cli can be long
const LIMITS: Limits = Limits {
    timeout: Duration::from_secs(30),
    max_bytes: 4 * 1024 * 1024,
};
// help runs one command may take while filling its subcommands
const RUN_BUDGET: usize = 400;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut gens = PathBuf::from("/gens");
    let mut bases = PathBuf::from("/gen/bases.json");
    let mut out = PathBuf::from("/out");
    let mut base = None;
    let mut plan = false;
    let mut selected = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |what: &str| {
            args.next()
                .ok_or_else(|| format!("{what} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--plan" => plan = true,
            "--gens" => gens = PathBuf::from(value("--gens")?),
            "--bases" => bases = PathBuf::from(value("--bases")?),
            "--out" => out = PathBuf::from(value("--out")?),
            "--base" => base = Some(value("--base")?),
            "-h" | "--help" => return Err(USAGE.into()),
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other}\n{USAGE}"));
            }
            command => selected.push(command.to_string()),
        }
    }
    let commands = read_gens(&gens, &selected)?;
    if plan {
        let bases: BTreeMap<String, Base> = read_json(&bases)?;
        for (name, commands) in by_base(&commands) {
            let base = bases
                .get(name)
                .ok_or_else(|| format!("{}: unknown base {name}", commands[0].name))?;
            println!("{name}\t{}\t{}", base.image, setup(base, &commands));
        }
        return Ok(());
    }
    let base = base.ok_or_else(|| USAGE.to_string())?;
    let commands = by_base(&commands).remove(base.as_str()).unwrap_or_default();
    generate(&commands, &out)
}

/// a container image and the command that installs packages in it
#[derive(Deserialize)]
struct Base {
    image: String,
    install: String,
}

/// the gens of `selected` commands, of all of them when none are. handwritten ones have
/// nothing to generate
fn read_gens(dir: &Path, selected: &[String]) -> Result<Vec<Command>, String> {
    let mut names = selected.to_vec();
    if names.is_empty() {
        names = std::fs::read_dir(dir)
            .map_err(|error| format!("can't read {}: {error}", dir.display()))?
            .flatten()
            .filter_map(|entry| Some(entry.file_name().to_str()?.strip_suffix(".json")?.into()))
            .collect();
        names.sort();
    }
    let mut commands = Vec::new();
    for name in names {
        let mut command: Command = read_json(&dir.join(format!("{name}.json")))?;
        command.name = name;
        if !command.handwritten {
            commands.push(command);
        } else if !selected.is_empty() {
            eprintln!("{}: written by hand, skipped", command.name);
        }
    }
    Ok(commands)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("can't read {}: {error}", path.display()))?;
    serde_json_lenient::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

fn by_base(commands: &[Command]) -> BTreeMap<&str, Vec<&Command>> {
    let mut bases: BTreeMap<&str, Vec<&Command>> = BTreeMap::new();
    for command in commands {
        bases.entry(&command.base).or_default().push(command);
    }
    bases
}

/// the shell script that installs the programs of `commands`: all packages at once, then
/// each gen's own steps, where a failed one costs only its own spec
fn setup(base: &Base, commands: &[&Command]) -> String {
    let packages: BTreeSet<&str> = commands
        .iter()
        .flat_map(|command| command.packages.iter().map(String::as_str))
        .collect();
    let mut steps = Vec::new();
    if !packages.is_empty() {
        let packages: Vec<&str> = packages.into_iter().collect();
        steps.push(format!("{} {} || exit 1", base.install, packages.join(" ")));
    }
    for command in commands {
        if let Some(install) = &command.install {
            steps.push(format!(
                "( {install} ) || echo '{}: install failed' >&2",
                command.name
            ));
        }
    }
    steps.push("true".into());
    steps.join("; ")
}

/// one program of a group and what its help needs
#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Command {
    /// the gen's file name
    #[serde(skip)]
    name: String,
    /// the container it runs in, a key of bases.json
    base: String,
    /// distro packages that ship the program
    packages: Vec<String>,
    /// shell command that installs what no package has
    install: Option<String>,
    /// shell command that prints the whole spec, for programs without parseable help. its
    /// spec is shipped packed, see `pack.rs`
    script: Option<String>,
    description: Option<String>,
    /// arguments that print the program's help
    help: Vec<String>,
    /// arguments that print a subcommand's help, `{}` stands for its path (so a recipe can
    /// use `["help", "{}"]`); none disables recursion
    sub_help: Option<Vec<String>>,
    /// levels of subcommands to ask for help, 0 keeps only what the top help lists
    depth: usize,
    /// section titles that list commands, none means titles mentioning commands
    sections: Option<Vec<String>>,
    /// the top options are also taken after subcommands
    persistent: bool,
    /// subcommands listed first, in this order
    top: Vec<String>,
    /// what the program takes, overriding the usage line
    args: Option<Args>,
    /// arguments of subcommands by their path, like `install` or `pip install`
    sub_args: HashMap<String, Args>,
    /// merged over the generated spec
    overlay: Option<Value>,
    /// the spec is written by hand and regeneration leaves it alone
    handwritten: bool,
    /// more invocations whose help is merged into the top spec, like pacman's operations
    extra_help: Vec<Vec<String>>,
    extra_options: Vec<Opt>,
    extra_subcommands: Vec<Spec>,
}

impl Default for Command {
    fn default() -> Self {
        Command {
            name: String::new(),
            base: String::new(),
            packages: Vec::new(),
            install: None,
            script: None,
            description: None,
            help: vec!["--help".into()],
            sub_help: Some(vec!["{}".into(), "--help".into()]),
            depth: 2,
            sections: None,
            persistent: false,
            top: Vec::new(),
            args: None,
            sub_args: HashMap::new(),
            overlay: None,
            handwritten: false,
            extra_help: Vec::new(),
            extra_options: Vec::new(),
            extra_subcommands: Vec::new(),
        }
    }
}

fn generate(commands: &[&Command], out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out)
        .map_err(|error| format!("can't create {}: {error}", out.display()))?;
    let mut failed = Vec::new();
    for command in commands {
        if let Some(script) = &command.script {
            let path = out.join(format!("{}.json.gz", command.name));
            match run_script(&command.name, script, &path) {
                Ok(()) => println!("{}", path.display()),
                Err(error) => {
                    eprintln!("{}: {error}", command.name);
                    failed.push(command.name.as_str());
                }
            }
            continue;
        }
        match build(command) {
            Ok(spec) => {
                let path = out.join(format!("{}.json", command.name));
                report_losses(&command.name, old_spec(&path), &spec);
                let json = serde_json_lenient::to_string_pretty(&spec)
                    .map_err(|error| format!("{}: {error}", command.name))?;
                std::fs::write(&path, json + "\n")
                    .map_err(|error| format!("can't write {}: {error}", path.display()))?;
                println!(
                    "{}: {} subcommands, {} options",
                    path.display(),
                    spec.subcommands.len(),
                    spec.options.len()
                );
            }
            Err(error) => {
                eprintln!("{}: {error}", command.name);
                failed.push(command.name.as_str());
            }
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(format!("no usable help for: {}", failed.join(", "))),
    }
}

/// the spec that is about to be replaced, if there is one
fn old_spec(path: &Path) -> Option<Spec> {
    let bytes = std::fs::read(path).ok()?;
    if path.extension().is_some_and(|ext| ext == "gz") {
        return pack::Packed::open(bytes.into()).ok()?.whole();
    }
    compcore_spec::parse(&String::from_utf8_lossy(&bytes)).ok()
}

/// prints what the new spec no longer has, the program dropped it or the parser broke
fn report_losses(name: &str, old: Option<Spec>, new: &Spec) {
    let lost = old.map(|old| losses(&old, new)).unwrap_or_default();
    if !lost.is_empty() {
        eprintln!("{name} lost {}:\n  {}", lost.len(), lost.join("\n  "));
    }
}

fn losses(old: &Spec, new: &Spec) -> Vec<String> {
    let (old, new) = (facts(old), facts(new));
    let mut lost = Vec::new();
    for (path, had) in &old {
        match new.get(path) {
            None => lost.push(format!("{path}: gone")),
            Some(has) => lost.extend(had.difference(has).map(|what| format!("{path}: no {what}"))),
        }
    }
    lost
}

/// what is known about every subcommand and option, by its path and each of its names
fn facts(spec: &Spec) -> BTreeMap<String, BTreeSet<String>> {
    fn about(description: &Option<String>, args: &[Arg]) -> BTreeSet<String> {
        let mut facts = BTreeSet::new();
        if description.is_some() {
            facts.insert("description".to_string());
        }
        for arg in args {
            facts.insert("argument".to_string());
            facts.extend(
                arg.template
                    .all()
                    .iter()
                    .map(|one| format!("template {one}")),
            );
            for value in &arg.suggestions {
                let names = match value {
                    Suggestion::Plain(name) => std::slice::from_ref(name),
                    Suggestion::Full { name, .. } => name.all(),
                };
                facts.extend(names.iter().map(|name| format!("value {name}")));
            }
        }
        facts
    }
    fn walk(spec: &Spec, path: &str, out: &mut BTreeMap<String, BTreeSet<String>>) {
        out.insert(path.to_string(), about(&spec.description, spec.args.all()));
        for option in &spec.options {
            for name in option.name.all() {
                out.entry(format!("{path} {name}"))
                    .or_default()
                    .extend(about(&option.description, option.args.all()));
            }
        }
        for sub in &spec.subcommands {
            for name in sub.name.all() {
                walk(sub, &format!("{path} {name}"), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    let name = spec.name.all().first().map_or("", String::as_str);
    walk(spec, name, &mut out);
    out
}

/// writes the spec `script` prints to `path`, packed
fn run_script(name: &str, script: &str, path: &Path) -> Result<(), String> {
    let output = std::process::Command::new("sh")
        .args(["-c", script])
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|error| format!("can't run its script: {error}"))?;
    if !output.status.success() {
        return Err("its script failed".into());
    }
    let spec = compcore_spec::parse(&String::from_utf8_lossy(&output.stdout))
        .map_err(|error| format!("its script printed no spec: {error}"))?;
    let packed = pack::pack(&spec)?;
    let whole = pack::Packed::open(packed.clone().into())?.whole();
    if whole.as_ref() != Some(&spec) {
        return Err("packing changed its spec".into());
    }
    report_losses(name, old_spec(path), &spec);
    std::fs::write(path, packed).map_err(|error| format!("can't write {}: {error}", path.display()))
}

/// a spec from the program's help, filled and overlaid
fn build(command: &Command) -> Result<Spec, String> {
    let hints = Hints {
        sections: command.sections.clone(),
    };
    let text = help_text(&command.name, &command.help);
    if text.trim().is_empty() {
        return Err("printed no help".into());
    }
    let mut spec = help::parse_help_with(&command.name, &text, &hints);
    if let Some(description) = &command.description {
        spec.description = Some(description.clone());
    }
    if let Some(args) = &command.args {
        spec.args = args.clone();
    }
    // openssl lists its commands in a grid without descriptions, they come from the recipe
    spec.subcommands.extend(command.extra_subcommands.clone());
    priorities(&mut spec.subcommands, &command.top);
    for args in &command.extra_help {
        let text = help_text(&command.name, args);
        if text.trim().is_empty() {
            continue;
        }
        let extra = help::parse_help_with(&command.name, &text, &hints);
        merge_extra(&mut spec, extra);
    }
    // after the extra help, kubectl's global options are only in `kubectl options`
    if command.persistent {
        for option in &mut spec.options {
            option.is_persistent = true;
        }
    }
    if command.depth > 0
        && let Some(template) = &command.sub_help
    {
        let mut budget = RUN_BUDGET;
        fill(
            &mut spec,
            &command.name,
            &[],
            template,
            &hints,
            command.depth,
            &mut budget,
        );
    }
    apply_sub_args(&mut spec, &command.sub_args, "");
    spec.options.extend(command.extra_options.clone());
    if let Some(overlay) = &command.overlay {
        apply_overlay(&mut spec, overlay)?;
    }
    let top = spec.options.clone();
    inherit_values(&mut spec.subcommands, &top);
    match spec.usable() {
        true => Ok(spec),
        false => Err("help lists no options, subcommands or arguments".into()),
    }
}

fn help_text(program: &str, args: &[String]) -> String {
    runner::run_help(Path::new(program), args, None, LIMITS)
}

fn priorities(subcommands: &mut [Spec], top: &[String]) {
    for sub in subcommands {
        if let Some(ix) = top.iter().position(|name| sub.name.contains(name)) {
            sub.priority = Some(76u8.saturating_sub((ix / 4) as u8));
        }
    }
}

fn apply_sub_args(spec: &mut Spec, map: &HashMap<String, Args>, prefix: &str) {
    for sub in &mut spec.subcommands {
        let name = sub.name.all()[0].clone();
        let path = match prefix.is_empty() {
            true => name,
            false => format!("{prefix} {name}"),
        };
        if let Some(args) = map.get(&path) {
            sub.args = args.clone();
        }
        apply_sub_args(sub, map, &path);
    }
}

/// ask every subcommand for its own help, `depth` levels down
fn fill(
    spec: &mut Spec,
    program: &str,
    prefix: &[String],
    template: &[String],
    hints: &Hints,
    depth: usize,
    budget: &mut usize,
) {
    if depth == 0 {
        return;
    }
    let subcommands = std::mem::take(&mut spec.subcommands);
    for mut sub in subcommands {
        if *budget == 0 {
            spec.subcommands.push(sub);
            continue;
        }
        let name = sub.name.all()[0].clone();
        let mut path = prefix.to_vec();
        path.push(name);
        let args: Vec<String> = template
            .iter()
            .flat_map(|part| match part.as_str() {
                "{}" => path.clone(),
                _ => vec![part.clone()],
            })
            .collect();
        *budget -= 1;
        let text = help_text(program, &args);
        if !text.trim().is_empty() {
            // yargs prints the whole path before each command, the parser strips it
            let shown = format!("{program} {}", path.join(" "));
            let parsed = help::parse_help_as(path.last().unwrap(), &text, &shown, hints);
            merge_child(&mut sub, parsed);
            fill(&mut sub, program, &path, template, hints, depth - 1, budget);
        }
        spec.subcommands.push(sub);
    }
}

fn merge_extra(spec: &mut Spec, extra: Spec) {
    for option in extra.options {
        // pacman's -c is --clean or --cascade by its operation, both long names are kept
        let taken = |name: &str| spec.options.iter().any(|have| have.name.contains(name));
        if let Some(option) = option.without(taken) {
            spec.options.push(option);
        }
    }
    for sub in extra.subcommands {
        let known = sub
            .name
            .all()
            .iter()
            .any(|name| spec.subcommands.iter().any(|have| have.name.contains(name)));
        if !known {
            spec.subcommands.push(sub);
        }
    }
    if spec.args.all().is_empty() {
        spec.args = extra.args;
    }
}

/// a subcommand that repeats an option of the command takes the same values, which only the
/// top one may have from the overlay
fn inherit_values(subcommands: &mut [Spec], top: &[Opt]) {
    for sub in subcommands {
        for option in &mut sub.options {
            let Some(arg) = option.args.at(0) else {
                continue;
            };
            let bare = arg.suggestions.is_empty() && arg.template.all().is_empty();
            let same = top.iter().find(|have| {
                option
                    .name
                    .all()
                    .iter()
                    .any(|name| have.name.contains(name))
                    && have.args.at(0).is_some_and(|have| have.name == arg.name)
            });
            if let Some(same) = same.filter(|_| bare) {
                option.args = same.args.clone();
            }
        }
        inherit_values(&mut sub.subcommands, top);
    }
}

fn apply_overlay(spec: &mut Spec, overlay: &Value) -> Result<(), String> {
    let mut base =
        serde_json_lenient::to_value(spec.clone()).map_err(|error| format!("overlay: {error}"))?;
    merge_value(&mut base, overlay);
    *spec = serde_json_lenient::from_value(base).map_err(|error| format!("overlay: {error}"))?;
    Ok(())
}

/// an overlay wins over the generated spec. objects merge, arrays of named items merge by
/// name, other arrays replace
fn merge_value(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(key) {
                    Some(slot) => merge_value(slot, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (Value::Array(base), Value::Array(overlay)) if named(base) && named(overlay) => {
            merge_named(base, overlay);
        }
        (base, overlay) => *base = overlay.clone(),
    }
}

fn named(items: &[Value]) -> bool {
    !items.is_empty() && items.iter().all(|item| item.get("name").is_some())
}

fn merge_named(base: &mut Vec<Value>, overlay: &[Value]) {
    for item in overlay {
        let names = names_of(item);
        let known = base
            .iter()
            .position(|have| names_of(have).iter().any(|name| names.contains(name)));
        match known {
            Some(ix) => merge_value(&mut base[ix], item),
            None => base.push(item.clone()),
        }
    }
}

fn names_of(value: &Value) -> Vec<String> {
    match value.get("name") {
        Some(Value::String(name)) => vec![name.clone()],
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlays_merge_by_name() {
        let mut base: Value = serde_json_lenient::from_str(
            r#"{"name":"t","options":[{"name":"-a","description":"a"},{"name":"-b"}],
                "top":["one"]}"#,
        )
        .unwrap();
        let overlay: Value = serde_json_lenient::from_str(
            r#"{"description":"mine","options":[{"name":"-b","description":"b"},
                {"name":"-c"}],"top":["two"]}"#,
        )
        .unwrap();
        merge_value(&mut base, &overlay);
        assert_eq!(base["description"], "mine");
        // -a stays, -b got its description, -c is new
        let options = base["options"].as_array().unwrap();
        assert_eq!(options.len(), 3);
        assert_eq!(options[0]["description"], "a");
        assert_eq!(options[1]["description"], "b");
        assert_eq!(options[2]["name"], "-c");
        // plain arrays replace whole
        assert_eq!(base["top"].as_array().unwrap().len(), 1);
        assert_eq!(base["top"][0], "two");
    }

    #[test]
    fn sub_args_match_the_whole_path() {
        let mut spec: Spec = serde_json_lenient::from_str(
            r#"{"name":"t","subcommands":[{"name":"pip","subcommands":[{"name":"install"}]}]}"#,
        )
        .unwrap();
        let mut map = HashMap::new();
        map.insert(
            "pip install".to_string(),
            serde_json_lenient::from_str(r#"{"name":"package"}"#).unwrap(),
        );
        apply_sub_args(&mut spec, &map, "");
        let pip = &spec.subcommands[0];
        assert_eq!(
            pip.subcommands[0].args.at(0).unwrap().name.as_deref(),
            Some("package")
        );
    }

    #[test]
    fn every_spec_has_a_gen_with_a_known_base() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let names = |dir: &str| -> BTreeSet<String> {
            std::fs::read_dir(root.join(dir))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .map(|name| name.split(".json").next().unwrap().to_string())
                .collect()
        };
        assert_eq!(names("gens"), names("specs"));
        let bases: BTreeMap<String, Base> =
            read_json(&root.join("tools/generator/bases.json")).unwrap();
        for command in read_gens(&root.join("gens"), &[]).unwrap() {
            assert!(bases.contains_key(&command.base), "{}", command.name);
        }
    }

    #[test]
    fn setup_installs_packages_once_then_each_gens_own_steps() {
        let base = Base {
            image: "image".into(),
            install: "get".into(),
        };
        let one = Command {
            packages: vec!["b".into(), "a".into()],
            ..Command::default()
        };
        let two = Command {
            name: "two".into(),
            packages: vec!["a".into()],
            install: Some("make two".into()),
            ..Command::default()
        };
        assert_eq!(
            setup(&base, &[&one, &two]),
            "get a b || exit 1; ( make two ) || echo 'two: install failed' >&2; true"
        );
    }

    #[test]
    fn repeated_options_take_the_values_of_the_top_one() {
        let mut spec: Spec = serde_json_lenient::from_str(
            r#"{"name":"t",
                "options":[{"name":"--dir","args":{"name":"dir","template":"folders"}}],
                "subcommands":[{"name":"a","options":[
                    {"name":["-d","--dir"],"args":{"name":"dir"}},
                    {"name":"--dir","args":{"name":"other"}}]}]}"#,
        )
        .unwrap();
        let top = spec.options.clone();
        inherit_values(&mut spec.subcommands, &top);
        let options = &spec.subcommands[0].options;
        assert!(options[0].args.at(0).unwrap().template.folders());
        assert!(!options[1].args.at(0).unwrap().template.folders());
    }

    #[test]
    fn extra_help_adds_the_names_that_are_new() {
        let options = |json: &str| Spec {
            options: serde_json_lenient::from_str(json).unwrap(),
            ..Spec::default()
        };
        let mut spec = options(r#"[{"name":["-c","--clean"]}]"#);
        merge_extra(
            &mut spec,
            options(r#"[{"name":["-c","--cascade"]},{"name":["-c","--clean"]}]"#),
        );
        assert_eq!(spec.options.len(), 2);
        assert_eq!(spec.options[1].name.all(), ["--cascade"]);
    }

    #[test]
    fn losses_of_a_new_spec_are_found() {
        let spec = |json: &str| -> Spec { serde_json_lenient::from_str(json).unwrap() };
        let old = spec(
            r#"{"name":"t","options":[{"name":["-a","--all"],"description":"a"}],
                "subcommands":[{"name":"s","options":[
                    {"name":"--when","args":{"suggestions":["now","later"],"template":"folders"}}]}]}"#,
        );
        let new = spec(
            r#"{"name":"t","options":[{"name":"--all"},{"name":"--new"}],
                "subcommands":[{"name":"s","options":[
                    {"name":"--when","args":{"suggestions":["now"]}}]}]}"#,
        );
        assert_eq!(
            losses(&old, &new),
            [
                "t --all: no description",
                "t -a: gone",
                "t s --when: no template folders",
                "t s --when: no value later",
            ]
        );
        assert!(losses(&old, &old).is_empty());
    }
}
