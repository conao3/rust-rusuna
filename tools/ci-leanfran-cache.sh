#!/usr/bin/env bash
set -euo pipefail

mode=${1:-}
dir=${2:-}
if [ -z "$mode" ] || [ -z "$dir" ]; then
	echo "usage: ci-leanfran-cache.sh save|restore DIR" >&2
	exit 2
fi
case "$mode" in
save)
	mkdir -p "$dir"
	mapfile -t roots < <(
		nix develop --command bash -euo pipefail -c '
			for bin in leanfran cargo-leanfran leankeel; do
				resolved=$(readlink -f "$(command -v "$bin")")
				rest=${resolved#/nix/store/}
				printf "/nix/store/%s\n" "${rest%%/*}"
			done
		'
	)
	exported=()
	while IFS= read -r path; do
		if ! nix path-info --sigs "$path" | grep -q 'cache\.nixos\.org-1:'; then
			exported+=("$path")
		fi
	done < <(nix-store --query --requisites "${roots[@]}")
	if [ "${#exported[@]}" -eq 0 ]; then
		exported=("${roots[@]}")
	fi
	printf '%s\n' "${exported[@]}" >"$dir/exported"
	nix-store --query --references "${exported[@]}" | sort -u | grep -vxFf "$dir/exported" >"$dir/references" || true
	rm -f "$dir/exported"
	nix-store --export "${exported[@]}" | zstd -q -f -o "$dir/leanfran.nar.zst"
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
