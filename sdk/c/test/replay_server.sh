# shellcheck shell=bash
# Sourced by the C and Zig e2e runners: start a stub provider and a `drsg serve`
# relaying to it, export DRSG_REPLAY_URL, and add both to $replay_pids.
# Needs $bin (the drsg binary) and $tmp (a scratch directory).

: "${bin:?}" "${tmp:?}"
replay_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
free_port() {
    python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}
provider_port="$(free_port)"
replay_port="$(free_port)"
python3 "$replay_here/fake_provider.py" "$provider_port" &
replay_pids="$!"
printf '[replay.upstream]\nopenai = "http://127.0.0.1:%s"\n' "$provider_port" >"$tmp/replay.toml"
"$bin" --config "$tmp/replay.toml" --db "$tmp/replay.drsg" serve --addr "127.0.0.1:$replay_port" >/dev/null 2>&1 &
replay_pids="$replay_pids $!"
export DRSG_REPLAY_URL="http://127.0.0.1:$replay_port"
for p in "$provider_port" "$replay_port"; do
    for _ in $(seq 1 100); do
        if python3 -c "import socket,sys; s=socket.socket(); sys.exit(0 if s.connect_ex(('127.0.0.1',$p))==0 else 1)"; then
            break
        fi
        sleep 0.05
    done
done
