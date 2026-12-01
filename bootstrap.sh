#!/usr/bin/env bash
set -e

# Run on the build box. Only Bash code goes to stdout.
abort() {
    printf 'devplay bootstrap: %s\n' "$1" >&2
    printf 'exit 1\n'
    exit 1
}

[[ $# -le 1 ]] || abort 'usage: bootstrap.sh [[user@]ssh-host]'
[[ -n ${SSH_CONNECTION:-} ]] || abort 'run this script over SSH and pipe its output to Bash'
read -r client _ address port extra <<< "$SSH_CONNECTION"
if [[ -z $client || ! $address =~ ^[0-9a-fA-F:.]+$ || ! $port =~ ^[1-9][0-9]{0,4}$ || -n $extra ]] || (( port > 65535 )); then
    abort 'invalid SSH_CONNECTION'
fi

repo=$(CDPATH= cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P) || abort 'cannot locate the Devplay checkout'
if [[ $repo == *[\*\?\[\]\\]* || $repo == *[[:cntrl:]]* ]]; then
    abort "Devplay cannot use this checkout path: $repo"
fi
[[ -f $repo/devplay.toml && -r $repo/devplay.toml ]] || abort "missing readable recipe: $repo/devplay.toml"

builds=
for platform in linux-x86_64 linux-aarch64 macos-x86_64 macos-aarch64; do
    binary=$repo/zig-out/$platform/dp
    if [[ -f $binary && -s $binary && -r $binary && -x $binary ]]; then
        builds+=" $platform"
    fi
done
[[ -n $builds ]] || abort 'no executable Devplay builds in zig-out; run mise run build on the build box'

if [[ $# == 1 ]]; then
    host=$1
    [[ $host =~ ^([a-zA-Z0-9_.][a-zA-Z0-9_.-]*@)?[a-zA-Z0-9_.][a-zA-Z0-9_.-]*$ ]] || abort 'expected an SSH hostname or config alias, optionally prefixed with user@'
    port=
    source=$host:$repo
else
    user=$(id -un) || abort 'cannot determine the SSH login user'
    if [[ $address == *:* ]]; then
        address=[$address]
    fi
    host=$user@$address
    source=ssh://$host:$port$repo
fi

# The subshell keeps Bash from starting the install with a partial SSH response.
printf '(\nset -eu\n'
printf 'repo=%q\nhost=%q\nport=%q\nsource=%q\nbuilds=%q\n' "$repo" "$host" "$port" "$source" "$builds"
cat <<'LOCAL'
die() {
    printf 'devplay bootstrap: %s\n' "$1" >&2
    exit 1
}

case $(uname -s):$(uname -m) in
    Linux:x86_64) platform=linux-x86_64 ;;
    Linux:aarch64) platform=linux-aarch64 ;;
    Darwin:x86_64) platform=macos-x86_64 ;;
    Darwin:arm64) platform=macos-aarch64 ;;
    *) die 'supported platforms are Linux and macOS on x86-64 and ARM64' ;;
esac
[[ "$builds " == *" $platform "* ]] || die "missing executable zig-out/$platform/dp; run mise run build -Dplatform=$platform on the build box"

for tool in ssh scp rsync; do
    command -v "$tool" >/dev/null || die "install $tool on this machine first"
done

scratch=$(mktemp -d "${TMPDIR:-/tmp}/devplay-bootstrap.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
dp=$scratch/dp

copy=(scp)
if [[ -n $port ]]; then
    copy+=(-P "$port")
fi
"${copy[@]}" -- "$host:${repo%/}/zig-out/$platform/dp" "$dp" </dev/null
chmod u+x "$dp"
"$dp" --version >/dev/null || die "downloaded dp cannot run on this machine ($platform)"

# Match dp's data directory lookup so we can update before touching aliases.
data_dir=${XDG_DATA_HOME:-}
if [[ $data_dir != /* ]]; then
    data_dir=$HOME/.local/share
fi
if [[ -L $data_dir/devplay/installed/dp/current ]]; then
    "$dp" update dp
    exit
fi

# Reuse the alias left by an earlier install attempt.
aliases=$("$dp" list)
if ! grep -Fxq -- "dp"$'\t'"${source%/}/" <<< "$aliases"; then
    "$dp" add dp "$source"
fi
PATH="${PATH:+$PATH:}$HOME/.local/bin" "$dp" install dp
if ! command -v dp >/dev/null; then
    printf 'Add %s to PATH to run dp from your shell.\n' "$HOME/.local/bin"
fi
)
LOCAL
