#!/bin/sh
# regenerate the bundled completion specs from the programs themselves, inside throwaway
# containers, so nothing a gen runs touches the host. writes into specs/.
#   sh tools/generator/generate.sh [command...]     all of them when none is given
# how each spec is made is data in gens/<command>.json, the images are in bases.json; the
# parser is the same one the engine runs at runtime (crates/compcore-spec).
set -e
dir=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$dir/../.." && pwd)

# the generator runs in every distro image, so build it static once. this also keeps it
# independent of the host
case $(uname -m) in
x86_64) target=x86_64-unknown-linux-musl ;;
aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
*)
	echo "unsupported host architecture $(uname -m)" >&2
	exit 1
	;;
esac
tool="$root/target/podman/$target/release/compcore-gen"

podman build -q -t compcore-dev - <"$root/Containerfile" >/dev/null
podman run --rm -v "$root":/src:Z \
	-v compcore-cargo-registry:/usr/local/cargo/registry \
	-v compcore-cargo-git:/usr/local/cargo/git \
	compcore-dev cargo build -q --release --target "$target" -p compcore-gen

plan=$(podman run --rm -v "$dir":/gen:ro,z -v "$root/gens":/gens:ro,z -v "$tool":/tool:ro,z \
	compcore-dev /tool --plan "$@")

# one container per base, all at once
pids=
while IFS="$(printf '\t')" read -r base image setup; do
	[ -n "$base" ] || continue
	podman run --rm -v "$dir":/gen:ro,z -v "$root/gens":/gens:ro,z -v "$root/specs":/out:z \
		-v "$tool":/tool:ro,z "$image" \
		sh -c "{ $setup; } >/dev/null && exec /tool --base $base \"\$@\"" sh "$@" </dev/null &
	pids="$pids $!"
done <<EOF
$plan
EOF
status=0
for pid in $pids; do
	wait "$pid" || status=1
done
exit $status
