"""az spec from the command table and help of the installed azure cli (pip install azure-cli):
every group and command with its options, as one json spec. run inside the container, writes
it to stdout"""

import json
import logging
import re
import sys

from azure.cli.core import get_default_cli
from azure.cli.core.file_util import create_invoker_and_load_cmds_and_args, get_all_help


# every command takes these, they go on az once
GLOBAL = {"--help", "-h", "--debug", "--verbose", "--only-show-errors", "--output", "-o", "--query", "--subscription"}


def sentence(text: str | None) -> str | None:
    text = re.sub(r"\s+", " ", re.sub(r"<[^>]+>", "", str(text or ""))).strip()
    return re.split(r"(?<=[.!?])\s", text, maxsplit=1)[0].rstrip(".") or None


def described(spec: dict, text: str | None) -> dict:
    if found := sentence(text):
        spec["description"] = found
    return spec


def options(command, helps: dict[str, str]) -> list[dict]:
    found = []
    for argument in command.arguments.values():
        settings = argument.type.settings
        names = [name for name in settings.get("options_list") or [] if str(name).startswith("-")]
        # deprecated spellings are objects, internal arguments are ignored by az itself
        names = [name for name in names if isinstance(name, str) and name not in GLOBAL]
        action = settings.get("action")
        if not names or getattr(action, "__name__", "") == "IgnoreAction":
            continue
        spec = described({"name": names if len(names) > 1 else names[0]}, helps.get(names[0]))
        if action not in ("store_true", "store_false"):
            spec["args"] = {}
            if choices := [str(choice) for choice in settings.get("choices") or []]:
                spec["args"]["suggestions"] = choices
            if settings.get("nargs") in ("?", "*"):
                spec["args"]["isOptional"] = True
        found.append(spec)
    return found


def main() -> None:
    logging.disable(logging.CRITICAL)
    out, sys.stdout = sys.stdout, sys.stderr
    cli = get_default_cli()
    create_invoker_and_load_cmds_and_args(cli)
    table = cli.invocation.commands_loader.command_table
    root = {"name": "az", "description": "Azure command line interface", "options": [
        {"name": ["--help", "-h"], "description": "Show the help", "isPersistent": True},
        {"name": "--debug", "description": "Show all debug logs", "isPersistent": True},
        {"name": "--verbose", "description": "Show more logs", "isPersistent": True},
        {"name": "--only-show-errors", "description": "Hide warnings", "isPersistent": True},
        {"name": ["--output", "-o"], "description": "Output format", "isPersistent": True, "args": {
            "suggestions": ["json", "jsonc", "none", "table", "tsv", "yaml", "yamlc"]}},
        {"name": "--query", "description": "JMESPath query of the output", "isPersistent": True, "args": {}},
        {"name": "--subscription", "description": "Name or id of the subscription", "isPersistent": True, "args": {}},
        {"name": "--version", "description": "Show the versions"},
    ]}
    nodes = {"": root}
    for help_file in sorted(get_all_help(cli), key=lambda file: file.command):
        path = help_file.command.strip()
        if not path:
            continue
        # a group sorts before what is in it
        parent, _, name = path.rpartition(" ")
        node = described({"name": name}, help_file.short_summary)
        helps = {name: parameter.short_summary
                 for parameter in getattr(help_file, "parameters", [])
                 for name in parameter.name_source}
        if path in table and (found := options(table[path], helps)):
            node["options"] = found
        nodes[path] = node
        nodes[parent].setdefault("subcommands", []).append(node)
    out.write(json.dumps(root, separators=(",", ":"), ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
