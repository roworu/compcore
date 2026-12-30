"""gcloud spec from the command tree the installed gcloud cli writes about itself (`gcloud meta
cli-trees update`): every group and command with its flags, as one json spec. run inside the
container with the path of the tree, writes it to stdout"""

import json
import re
import sys


def sentence(text: str | None) -> str | None:
    """the first sentence without the markup of the docs"""
    text = re.sub(r"\s+", " ", re.sub(r"[`*]|\b_(?=[A-Z])|(?<=[A-Z])_\b", "", text or "")).strip()
    return re.split(r"(?<=[.!?])\s", text, maxsplit=1)[0].rstrip(".") or None


def described(spec: dict, text: str | None) -> dict:
    if found := sentence(text):
        spec["description"] = found
    return spec


def flags(node: dict, shared: list, top: bool) -> list[dict]:
    found = []
    for name, flag in node["flags"].items():
        # flags used by many commands are stored once and referred to by index
        flag = shared[flag] if isinstance(flag, int) else flag
        # global ones go on gcloud once
        if flag["is_hidden"] or name.startswith("---") or flag["is_global"] != top:
            continue
        names = [name, *flag["alternative_names"]]
        spec = described({"name": names if len(names) > 1 else name}, flag["description"])
        if top:
            spec["isPersistent"] = True
        if flag["type"] != "bool":
            spec["args"] = {}
            if choices := flag["choices"]:
                spec["args"]["suggestions"] = [str(choice) for choice in choices]
        found.append(spec)
    return found


def convert(node: dict, shared: list, top: bool = False) -> dict:
    spec = described({"name": node["name"]}, node["capsule"])
    if options := flags(node, shared, top):
        spec["options"] = options
    subs = [convert(sub, shared) for _, sub in sorted(node["commands"].items()) if not sub["is_hidden"]]
    if subs:
        spec["subcommands"] = subs
    return spec


def main() -> None:
    with open(sys.argv[1]) as file:
        tree = json.load(file)
    spec = convert(tree, tree["SERIALIZED_FLAG_LIST"], top=True)
    spec["description"] = "Google Cloud command line interface"
    sys.stdout.write(json.dumps(spec, separators=(",", ":"), ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
