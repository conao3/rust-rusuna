#!/usr/bin/env bash
set -euo pipefail

mode=$1
dir=$2
case "$mode" in
save)
	mkdir -p "$dir"
	cli=$(nix develop --command printenv LEANFRAN_CLI)
	path=${cli%/bin/leanfran}
	nix-store --query --references "$path" | grep -vxF "$path" >"$dir/references"
	nix-store --export "$path" | zstd -q -f -o "$dir/leanfran.nar.zst"
	;;
restore)
	xargs -r nix-store --realise <"$dir/references" >/dev/null
	zstd -q -dc "$dir/leanfran.nar.zst" | nix-store --import >/dev/null
	;;
*)
	echo "usage: ci-leanfran-cache.sh save|restore DIR" >&2
	exit 2
	;;
esac
