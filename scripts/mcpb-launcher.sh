#!/bin/sh
# Chooses the reformed binary in this MCP bundle for the host operating system
# and processor architecture, then starts the stdio MCP server.
set -eu

fail() {
	printf 'reformed-agent.mcpb: %s\n' "$1" >&2
	exit 1
}

if command -v uname >/dev/null 2>&1; then
	uname_bin='uname'
elif [ -x /usr/bin/uname ]; then
	uname_bin=/usr/bin/uname
elif [ -x /bin/uname ]; then
	uname_bin=/bin/uname
else
	fail "uname is required."
fi

case "$0" in
*/*)
	here="${0%/*}"
	[ -n "$here" ] || here="/"
	;;
*)
	here="."
	;;
esac

system="$("$uname_bin" -s)"
machine="$("$uname_bin" -m)"

case "${system}:${machine}" in
Linux:x86_64 | Linux:amd64) target=linux-x64 ;;
Linux:aarch64 | Linux:arm64) target=linux-arm64 ;;
Darwin:aarch64 | Darwin:arm64) target=darwin-arm64 ;;
Darwin:x86_64 | Darwin:amd64) target=darwin-x64 ;;
Linux:* | Darwin:*) fail "unsupported processor: $machine" ;;
*) fail "unsupported operating system: $system" ;;
esac

server="$here/$target/reformed"
[ -x "$server" ] || fail "missing server binary: $server"
exec "$server" mcp serve "$@"
