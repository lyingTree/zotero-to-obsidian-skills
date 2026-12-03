#!/usr/bin/env bash
set -euo pipefail

[[ "$MSYSTEM" == UCRT64 ]]
destination="$(realpath -m "$1")"
[[ ! -e "$destination" ]]
mkdir -p "$destination"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
system32="$(cygpath -u "$SYSTEMROOT")/System32"

mupdf=mingw-w64-ucrt-x86_64-libmupdf-1.28.7-1-any.pkg.tar.zst
poppler=mingw-w64-ucrt-x86_64-poppler-26.10.0-1-any.pkg.tar.zst
mirror=https://mirror.msys2.org/mingw/ucrt64
curl --fail --silent --show-error --location "$mirror/$mupdf" -o "$work/$mupdf"
curl --fail --silent --show-error --location "$mirror/$poppler" -o "$work/$poppler"
(
    cd "$work"
    printf '%s  %s\n' \
        ea7945c30fd6c94a2c93242d79124b82f35beec38ebe8997bc08d0c691f687f5 "$mupdf" \
        29971b323692b327aeacbf643180c129af23219b8aaa0b5cbcffc05e95a6334a "$poppler" \
        | sha256sum --check
)
pacman --noconfirm -U "$work/$mupdf" "$work/$poppler"

cmake -S native-pdf -B "$work/build" -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build "$work/build"
cmake --install "$work/build" --prefix "$(cygpath -m "$destination")"

declare -A visited=()
declare -A owners=()
queue=("$destination/z2o_pdf_native.dll")
for ((index=0; index<${#queue[@]}; index++)); do
    binary="${queue[index]}"
    [[ -f "$binary" ]]
    objdump -p "$binary" > "$work/imports"
    while IFS= read -r dll; do
        dll="${dll,,}"
        [[ "$dll" =~ ^[a-z0-9_.+-]+\.dll$ ]] || exit 1
        [[ -z "${visited[$dll]:-}" ]] || continue
        visited[$dll]=1
        case "$dll" in api-ms-win-*|ext-ms-win-*) continue ;; esac
        if [[ -f "/ucrt64/bin/$dll" ]]; then
            cp -- "/ucrt64/bin/$dll" "$destination/$dll"
            queue+=("$destination/$dll")
            owner="$(pacman -Qoq "/ucrt64/bin/$dll")"
            owners[$owner]=1
        elif [[ ! -f "$system32/$dll" ]]; then
            printf 'Unresolved PDF runtime dependency: %s\n' "$dll" >&2
            exit 1
        fi
    done < <(awk '/DLL Name:/ {print $3}' "$work/imports")
done

owners[mingw-w64-ucrt-x86_64-libmupdf]=1
owners[mingw-w64-ucrt-x86_64-poppler]=1
owners[mingw-w64-ucrt-x86_64-poppler-data]=1
mkdir -p "$destination/share/poppler"
cp -RL -- /ucrt64/share/poppler/. "$destination/share/poppler/"
{
    for package in "${!owners[@]}"; do
        pacman -Q "$package"
        license="/ucrt64/share/licenses/${package#mingw-w64-ucrt-x86_64-}"
        if [[ -d "$license" ]]; then
            mkdir -p "$destination/licenses/$package"
            cp -RL -- "$license/." "$destination/licenses/$package/"
        fi
    done
} | sort > "$destination/packages.txt"
