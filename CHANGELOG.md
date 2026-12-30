# changelog

## 0.1.6 - 2026-12-30

- describe how each spec is generated in one `gens/<command>.json`
- complete shell aliases like what they stand for, the frontend sends them (`aliases` record)
- match letters in order (`git chk` finds `checkout`), below prefix and substring matches
- list what is run often and recently first, most of all in this folder or repository, the frontend sends the history (`history` record)
- complete variables, `$HO` to `$HOME`, the frontend sends the unexported ones (`variables` record)
- complete the scripts of `package.json` for npm, pnpm, yarn and bun
- add 27 specs: gcloud, az, ansible, psql, pg_dump, mysql, sqlite3, redis-cli, ffmpeg, cmake, ninja, vim, nvim, gcc, clang, gdb, strace, just, poetry, pytest and more
- read subcommands that argparse help lists as positional arguments
- complete the aliases of git and gh like what they stand for
- group make targets by their `##@ Title` sections
- read the man page of a command without a spec when its `--help` is unusable
- complete files on the host for `scp host:` and `rsync host:` when login asks nothing
- complete the folders zoxide knows for `z`, and add specs for z, zi and zoxide
- start the description of production values with `[prod]`
- read only the typed parts of the aws, gcloud and az specs: a few milliseconds the first time, and less memory
- update the dnf, uv, zypper, llama-cli, claude and pacman specs
- help parser: names padded into columns, dashes inside words, and options mentioned in prose

## 0.1.5 - 2026-12-22

- complete ssh hosts and remotes, systemd units, process ids and names, users and groups
- add 60 specs: gh, jq, rg, kubectl, helm, terraform, node, systemd, network and disk tools
- read more help formats: all-caps section titles, kubectl flags, `[aliases: x]`
- sort process ids by number
- regenerate the apk, opencode, rm and pip specs

## 0.1.4 - 2026-11-20

- complete git refs, make targets, and docker and podman objects
- add specs for make and arch tools: makepkg, paru, yay, pacman-key, reflector
- read paru's argument column and `--[no]flag` options in help
- find the stashes of a git worktree
- add end-to-end tests with latency and memory budgets

## 0.1.3 - 2026-11-19

- add `--help` and `--version`

## 0.1.2 - 2026-11-19

- name release archives by `uname` system and machine, so one install command fits all

## 0.1.1 - 2026-11-19

- simplify the help parser, the `--help` probe and the build script

## 0.1.0 - 2026-11-18

- first release: `compcore complete` and `compcore serve`, bundled specs, and completion of
  programs, files, package names and the `--help` of unknown commands
