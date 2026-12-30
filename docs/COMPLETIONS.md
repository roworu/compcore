# completions

how the bundled specs are made, and how the engine turns a command line into candidates.
frontends only draw what it returns, see the README.

## part 1: how specs are made

there is one parser (`crates/compcore-spec`) and one spec format. the same parser runs at
build time to make the bundled cache and at runtime to read a command's help when no spec
knows it yet. adding a command is data: one `gens/<command>.json` says how
`specs/<command>.json` is made. one spec, one gen.

### rules

- **never run the programs on the host.** the generator runs every program it describes, so
  it only ever runs inside a throwaway podman container: `tools/generator/generate.sh`
  starts one, installs the programs, writes the json and removes the container. the container
  only sees `tools/generator/` and `gens/` (read only) and `specs/` (where specs are
  written).
- **specs are data, never code.** fig's `generators`, `script`, `custom` and function valued
  fields are ignored by the engine, so don't add them; they would only bloat the file. anything
  that would need running a command to know stays without suggestions. package names, git
  refs, make targets and docker or podman objects are the exceptions: specs ask for them with
  a template and the engine finds them itself, see part 2.
- **build specs from the real program**, its `--help` (or `help <cmd>`) in the container, not
  from memory. the parser is generic; an overlay is for what no help text can say: argument
  kinds, value suggestions, priorities, and programs whose help isn't in a parseable shape.
- one file per command: `specs/<command>.json`, `"name"` equal to the file name.
  the aws, gcloud and az specs are the exception, they are shipped packed as `<command>.json.gz`.

### the spec format

fig's spec format as json ([fig docs](https://fig.io/docs/reference/subcommand)), the subset
the engine reads:

```json
{
  "name": "tool",
  "description": "One line, capitalized, no final period",
  "subcommands": [
    { "name": ["remove", "rm"], "description": "Remove things", "priority": 76,
      "args": { "name": "file", "template": "filepaths", "isVariadic": true },
      "options": [ ... ], "subcommands": [ ... ] }
  ],
  "options": [
    { "name": ["-v", "--verbose"], "description": "Say more", "isPersistent": true, "isRepeatable": true },
    { "name": "--color", "args": { "name": "when", "isOptional": true, "suggestions": ["always", "never"] } },
    { "name": "--out", "args": { "name": "dir", "template": "folders" } }
  ],
  "args": [{ "name": "first", "suggestions": [{ "name": "a", "description": "The a value" }] }, { "name": "rest", "isVariadic": true }]
}
```

- `priority` 0 to 100, 50 when left out: give the few subcommands people type most 75 or 76,
  they are listed first. a gen's `top` list does it.
- an option whose argument isn't optional takes the next word, so set `args` only when it
  really takes one, and `"isOptional": true` for `--opt[=VALUE]` forms.
- `template`: `"filepaths"` (files and folders) or `"folders"`; args without one complete
  nothing, except their `suggestions`. `packages:<manager>`, `git:<branches|tags|remotes|refs|stashes>`,
  `make:targets`, `npm:scripts`, `<docker|podman>:<images|containers|volumes|networks>` (and `podman:pods`),
  `ssh:<hosts|remotes>`, `systemd:units`, `processes:<pids|names>` and
  `accounts:<users|groups>` and `zoxide:folders` complete what the system has, see part 2.
- `isPersistent` options are also taken after subcommands, use it for global options.
- `hidden` hides a name until it is typed whole.

### the parser

`crates/compcore-spec/src/help.rs` turns help text into the spec above. it is one pipeline,
not one parser per program:

- ansi and osc escapes are stripped, then rows are split at their name and description
  columns (two or more spaces or a tab), with wrapped description lines joined by indentation.
- options: `-a, --all`, `--file=FILE`, `--color[=WHEN]`, `-o <file>`, `-M --machine=NAME`,
  `-f FILE`, repeatable `...`; two options on one line (zip) are split.
- subcommands: `name   description`, `name, alias   description`, apt's `name - description`,
  yargs' program-prefixed names, under section titles mentioning commands (a gen can widen
  or narrow this with `sections`).
- values: `<a|b>`, `{a,b}`, `[a|b]`, `[possible values: ...]`, `allowed values: ...`, yargs
  `[choices: ...]`; annotations like `[env: ...]` and `[default: ...]` are dropped.
- argument names imply templates (`FILE`, `path`, `source`, `dir`, `folder`, ...), and a
  usage line's positionals become the command's `args` so even an unknown command completes
  files.

### generating specs

`gens/<command>.json` says where a program comes from and what its help needs:

```json
{
  "base": "opensuse",
  "description": "openSUSE package manager",
  "help": ["help"],
  "subHelp": ["help", "{}"],
  "sections": ["*"],
  "depth": 1,
  "top": ["install", "remove", "update"],
  "persistent": true,
  "subArgs": { "install": { "name": "package", "isVariadic": true } },
  "overlay": { "options": [{ "name": "--color", "args": { "suggestions": ["always"] } }] }
}
```

- `base`: the container image, a key of `tools/generator/bases.json` (`ubuntu`, `fedora`,
  `arch`, `opensuse`, `alpine`). gens on one base share a container.
- `packages`: distro packages that ship the program.
- `install`: a shell command for what no package has, like a release download.
- `help`: arguments that print the help, default `["--help"]`.
- `subHelp`: template for a subcommand's help, `{}` stands for its path; `depth` is how many
  levels down to ask (default 2), 0 keeps only the top help.
- `sections`: words a command list's section title contains; none means titles mentioning
  commands. `["*"]` reads every section except options, examples, files and prose.
- `top`: subcommands to list first, in order.
- `persistent`: the top options also work after subcommands.
- `args`: what the program takes, when the usage line isn't enough.
- `subArgs`: arguments by subcommand path, like `install` or `pip install`.
- `overlay`: json merged over the generated spec. objects merge, arrays of named items merge
  by name, other arrays replace. it holds priorities, suggestions and argument kinds the help
  can't express.
- `extraHelp`: more help invocations merged into the top spec, like pacman's per-operation
  help.
- `script`: a shell command that prints the whole spec, for programs without parseable help;
  the spec is packed.
- `handwritten`: the spec is written by hand and regeneration skips it.

#### add a command

1. find the image that ships it. ubuntu is the default, use another distro's image only for
   that distro's own tools (dnf and rpm from fedora, pacman from arch, zypper from opensuse,
   apk from alpine).
2. write its gen, for example `gens/jq.json`:

   ```json
   { "base": "ubuntu", "packages": ["jq"], "description": "Command-line JSON processor", "args": { "name": "filter" } }
   ```

   look at the raw help first, inside the container:

   ```sh
   podman run --rm -it docker.io/library/ubuntu:26.04 sh -c 'apt-get update && apt-get install -y jq && jq --help'
   ```

3. generate only that command: `sh tools/generator/generate.sh jq`.
4. read the json it wrote. check that subcommands aren't missing (a wrong `sections` is the
   usual cause), descriptions aren't cut mid-word nonsense, options that take a value have
   `args`, and files or folders have a template. fix it in the gen, not in the spec, so the
   next regeneration keeps the fix.
5. add the file to `BUNDLED` in `crates/compcore/src/spec.rs`, sorted. the test
   `every_bundled_spec_is_listed_and_parses` fails until every file is listed and parses.
6. run the tests (`sh scripts/build-test.sh`, see CLAUDE.md) and look at the candidates by
   hand: `compcore complete 'jq -'`.

programs whose help is a usage line or a man page only (git, ssh, scp, find, less, ip, man,
which, cd, docker, cargo, npm) are written by hand: write the json directly, from the
program's man page or `--help` read in the container, with `{ "handwritten": true }` as the
gen. runtime probing covers any other program the user has, see part 2.

#### refresh after an upgrade

`sh tools/generator/generate.sh` regenerates every spec, with names only those. it prints
what each spec lost against the file it replaces: options, descriptions, arguments and values.
that is fine when the program dropped them, otherwise the parser or the gen needs a fix.

`crates/compcore-spec/tests/help` has the real help of some programs and the spec the parser
reads from it. after a wanted parser change, write the specs again with `UPDATE_HELP=1 cargo
test -p compcore-spec real_help` and review their diff.

### aws, gcloud and az

aws prints no parseable help, it has command tables instead: its gen's `script` walks them in
the installed aws cli (`tools/generator/aws.py`): every
service, its operations with their first help sentence, their options, and fixed values of
up to 20 choices. option descriptions are only kept for the global options, they would
triple the size. the result is packed to
`specs/aws.json.gz` (`crates/compcore-spec/src/pack.rs`): a gzipped index with the services, then
every subcommand of more than 2 KiB gzipped on its own. the engine reads the index and the parts
of the subcommands being typed, a few milliseconds the first time instead of the whole spec.

gcloud and az work the same way: `gcloud.py` converts the command tree that gcloud writes about
itself, `az.py` reads the command table and help of the azure cli.


## part 2: the engine

### design

inshellisense (MIT, typescript on node) wraps the shell in its own pty and reads the command
line from the screen. the frontends get the exact buffer and cursor from zle, so its shell
layer is not used. its engine (split the line into words, walk the spec through
subcommands, options and their arguments, then filter by prefix) is ported to rust. bundling
node for it would add a runtime for little gain.

fig's specs (MIT) are typescript modules. the engine reads their json form, the subset in part 1;
`generators`, `script` and other code are ignored.

about 230 commands are bundled: core tools (ls, cp, grep, find, tar, curl, ssh, rsync, ps,
systemctl, journalctl, ...), package managers (apt, apt-get, apt-cache, dpkg, dnf, yum, rpm,
pacman, zypper, apk, brew, snap, flatpak, pip), git, gh, cargo, rustup, go, docker, podman,
buildah, kubectl, helm, terraform, node, npm, pnpm, yarn, bun, deno, python, tmux, ansible, psql, gcloud, az, aws with all
its services and operations, and the llama.cpp tools. each spec is embedded in the binary but only parsed
when its command is completed. a `<command>.json` in the specs folder the frontend passes
(`Specs::load(Some(dir), ..)`, `compcore --specs DIR`) replaces the bundled one.

an argument with a `packages:<manager>` template (apt, dnf or yum, pacman, zypper, apk, brew,
flatpak) completes the names in that manager's local cache, read once per process.

`git:` templates complete branches, tags, remotes, remote branches (`refs` has all three) and
stashes of the repository around the cwd, read from its `.git` files (loose refs,
packed-refs, config, the stash log), worktrees included. `make:targets` reads the makefile in
the cwd; a `## text` after a rule becomes its description, and targets below a
`##@ Title` are listed together with the title before it. `npm:scripts` lists the
scripts of the nearest `package.json`, with the command each one runs. `docker:` and `podman:`
templates run the program's own listing, kept for five seconds.

the aliases of git (`~/.gitconfig`, `~/.config/git/config`, `/etc/gitconfig`, the repository's
config and what they `include`, but not `includeIf`) and gh (`~/.config/gh/config.yml`) are
listed with the subcommands and complete like what they stand for, except the ones that run a
shell command.

`ssh:hosts` completes the `Host` names of `~/.ssh/config` and `/etc/ssh/ssh_config` (with
their `Include`s) and the unhashed names of `~/.ssh/known_hosts`; `ssh:remotes` gives the same
as `host:`, left open for the remote path of scp and rsync. once a host is typed, ssh lists its
folder, see safety. `systemd:units` lists the unit
files of the system and user unit folders. `processes:pids` and `processes:names` read
`/proc`, without kernel threads. `accounts:users` and `accounts:groups` read `/etc/passwd` and
`/etc/group`. `zoxide:folders` reads the database of zoxide, best folders first.

values from the system or project with `prod` or `production` as a whole part of their name, and
make targets with `[prod]` in their help, get a description that starts with `[prod]`, so a
frontend can make them stand out.

for a command with no spec, the engine (unless the frontend turns probing off) runs
`<command> [sub] --help` once, parses it with the same parser, and caches the result in memory
and in the cache folder the frontend gives `Specs::load` (keyed by the program's path, size and mtime, so a
new version is read again). the top help and its immediate subcommands are read, at most 24
of them, with a one second deadline each. probing only happens for bare command names found
on the shell's PATH: a command typed as `./tool` or `/opt/tool` never runs just because a word
was typed. bundled and user specs never probe. when the help is unusable, `man <command>` is run
with the same limits, and the options in its page are used.

each candidate has a kind: subcommand, suggestion, option, command, folder or file. that is
also the order of candidates that match equally well; frontends color them by kind.

names that start with the typed word come first, then those that contain it (from three
letters on), then those with its letters in order, like `chk` for `checkout`. of equally good
matches, words that followed the same command in the history come first: each use counts
more the more recent it is, and more in the same folder or repository.


### safety

bundled and user specs are declarative and never run anything. package names come from the
manager's local cache with cache-only queries (`apt-cache pkgnames`, `dnf -C repoquery
--available`, `pacman -Ssq`, `zypper --no-refresh search`, `apk search`, `brew formulae`,
`flatpak remote-ls --cached`): they print names, don't touch the network and change nothing.
git refs, make targets, scripts of package.json, ssh hosts, systemd units, processes, users and groups are read from
files, nothing runs. docker and podman objects come
from `<docker|podman> image ls`, `ps --all`, `volume ls`, `network ls` and `pod ps` with a
`--format`: they list, change nothing, and are bounded like a probe (one second, 1 MiB).
commands come from listing PATH, files from listing folders, the rest from the specs.

the files of a typed `host:path` come from `ssh <host> ls`, the only thing that uses the network.
it runs in batch mode, so it only works where login asks nothing, accepts no new host key,
forwards nothing and has two seconds. a listing is kept for 30 seconds, and a host that failed
is left alone for five minutes. like any ssh to that host it follows the user's ssh config.
`Request::probe_help` false and `compcore --no-probe` turn it off.

runtime probing starts a program that isn't one of these: the command the user is already typing, with stdin closed, a fixed `C` locale, pagers disabled, a one second
deadline and a 256 KiB output cap. it is on by default because it is the only way a random
cli gets useful completions; `Request::probe_help` false and `compcore --no-probe` turn it
off. when that help is unusable, `man` prints the command's page. it is still an implicit
execution path for a program on PATH, so providers beyond the ones above remain
unsupported.

### frontends

the engine knows nothing about the ui. a rust frontend links the crate and calls
`compcore::complete(&Request, &Specs)`, best off its ui thread. anything else runs
`compcore serve` once per session and talks to it over stdin and stdout (`crates/compcore/src/serve.rs`).
records end with a nul byte and their fields are split by `\x1f`:

```
request  seq \x1f cursor \x1f cwd \x1f PATH \x1f buffer
reply    seq \x1f start \x1f end ( \x1e label \x1f insert \x1f description \x1f kind )*
```

the shell's own state goes in records without a seq, sent at the start and when it changes. they
get no reply, and versions that don't know one ignore it:

```
aliases ( \x1f name \x1f value )*    replaces the aliases sent before
variables ( \x1f name )*    replaces the names sent before, exported ones aren't needed
history ( \x1f time \x1f cwd \x1f line )*    adds lines that were run, oldest first
```

time is in unix seconds, 0 when it isn't known, and cwd is empty when it isn't. the history
stays in memory, the newest 10,000 lines of it.

a rust frontend keeps a `Session` and calls `compcore::complete_with` instead. aliases are
expanded before the spec is looked up, so `gco ` completes like `git checkout `, and are
listed with the commands. `$HO` and `${HO` complete to variables, by name only: their values may
be secrets and are never sent or shown.

cursor, start and end count chars; the frontend replaces chars start..end with the picked
insert, which is already quoted for the shell. requests queued while one is answered replace
each other and only the newest gets a reply, so a frontend never needs a timeout: it waits
for the reply to its last request, which always comes (without candidates when the request
can't be completed), and drops replies to older seqs.
control chars in replies become spaces. compcore exits when its stdin ends.
