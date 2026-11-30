#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'USAGE'
Run a real testnet soak against a ZatBoard coordinator.

Usage:
  scripts/soak.sh [--dry-run] [--help]

Required environment:
  ZATBOARD_COORDINATOR_CONFIG  key=value config for the coordinator wallet
  ZATBOARD_CLIENT_CONFIG       path to client.conf for the client wallet
  SOAK_BOARD                   joined board name to exercise

Optional environment:
  ZATBOARD_COORDINATOR_BIN     coordinator binary (default zatboard-coordinator)
  ZATBOARD_BIN                 client binary (default zatboard)
  SOAK_HOURS                   run length, decimal allowed (default 72)
  SOAK_POLL_SECONDS            seconds between poll cycles (default 30)
  SOAK_ITERATION_SECONDS       seconds between client workloads (default 1800)
  SOAK_RESTART_HOURS           scheduled coordinator restart, 0 disables (default 12)
  SOAK_LOG                     TSV log path (default soak.log)
  SOAK_COMMAND_TIMEOUT         per-command timeout in seconds (default 600)
  SOAK_CRASH_DELAY             seconds before restarting a dead loop (default 10)

The client home is the directory that holds client.conf. The client user must
already be joined to SOAK_BOARD and funded. The harness logs in on every
iteration, so an expired token is recovered through the normal login path.

--dry-run validates the environment and prints the plan without touching the
network. The exit code is 0 when the plan is valid and 2 when validation fails.
USAGE
}

die() {
    printf 'soak: %s\n' "$*" >&2
    exit 2
}

validate_config() {
    local label=$1 path=$2 key
    [[ -n $path ]] || die "$label is not set"
    [[ -r $path ]] || die "$label is not readable: $path"
    for key in data_dir indexer chain; do
        grep -q "^${key}=" "$path" || die "$label is missing key ${key}: $path"
    done
}

validate_positive_int() {
    local label=$1 value=$2
    [[ $value =~ ^[0-9]+$ ]] || die "$label must be a positive integer, got: $value"
    if (( 10#$value < 1 )); then
        die "$label must be greater than zero"
    fi
}

validate_board() {
    local value=$1
    [[ $value =~ ^[A-Za-z0-9][A-Za-z0-9\ ._-]{0,63}$ ]] || die "SOAK_BOARD must be a board name of at most 64 characters, got: $value"
}

validate_nonnegative_int() {
    local label=$1 value=$2
    [[ $value =~ ^[0-9]+$ ]] || die "$label must be a non-negative integer, got: $value"
}

hours_to_seconds() {
    local label=$1 value=$2
    [[ $value =~ ^[0-9]+([.][0-9]+)?$ ]] || die "$label must be a decimal number of hours, got: $value"
    awk -v value="$value" 'BEGIN { exit !(value > 0) }' || die "$label must be greater than zero"
    awk -v value="$value" 'BEGIN { printf "%d", value * 3600 }'
}

resolve_bin() {
    local label=$1 value=$2 found
    if [[ $value == */* ]]; then
        [[ -x $value ]] || die "$label is not executable: $value"
        printf '%s' "$value"
        return
    fi
    found=$(command -v "$value" || true)
    [[ -n $found ]] || die "$label not found on PATH: $value"
    printf '%s' "$found"
}

log() {
    local event=$1 status=$2 detail=$3 iteration=${4:--}
    detail=${detail//$'\t'/ }
    detail=${detail//$'\n'/ }
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$(date +%s)" "$event" "$RUN" "$iteration" "$status" "$detail" >>"$SOAK_LOG"
}

log_balance_failure() {
    local who=$1 phase=$2
    log balance fail "who=$who phase=$phase error=unreadable" "-"
    failures=$((failures + 1))
}

read_coordinator_balance() {
    local bin=$1 config=$2 out value
    if ! out=$("$bin" balance --config "$config" 2>&1); then
        return 1
    fi
    value=$(printf '%s\n' "$out" | sed -n 's/^.*shielded_balance_zat=\([0-9][0-9]*\).*$/\1/p' | tail -n 1)
    [[ -n $value ]] || return 1
    printf '%s' "$value"
}

read_client_balance() {
    local bin=$1 out value
    if ! out=$("$bin" status "${BOARD_ARGS[@]}" 2>&1); then
        return 1
    fi
    value=$(printf '%s\n' "$out" | sed -n 's/^shielded_balance_zat=\([0-9][0-9]*\).*$/\1/p' | tail -n 1)
    [[ -n $value ]] || return 1
    printf '%s' "$value"
}

record_balance() {
    local who=$1 phase=$2 value
    case "$who" in
        client)
            value=$(read_client_balance "$CLIENT_BIN") || {
                log_balance_failure "$who" "$phase"
                return
            }
            ;;
        coordinator)
            value=$(read_coordinator_balance "$COORD_BIN" "$COORD_CONFIG") || {
                log_balance_failure "$who" "$phase"
                return
            }
            ;;
        *)
            die "unknown balance target: $who"
            ;;
    esac
    log balance ok "who=$who phase=$phase zats=$value" "-"
    case "$who:$phase" in
        client:start) CLIENT_START=$value ;;
        client:end) CLIENT_END=$value ;;
        coordinator:start) COORD_START=$value ;;
        coordinator:end) COORD_END=$value ;;
    esac
}

client_step() {
    local event=$1 detail=$2 rc out
    shift 2
    if out=$("${TIMEOUT_CMD[@]}" "$CLIENT_BIN" "$@" "${BOARD_ARGS[@]}" 2>&1); then
        rc=0
    else
        rc=$?
    fi
    if (( rc == 0 )); then
        successes=$((successes + 1))
        log "$event" ok "$detail"
        return 0
    fi
    failures=$((failures + 1))
    out=${out:0:160}
    log "$event" fail "exit=$rc $detail output=$out"
    return "$rc"
}

coordinator_loop() {
    local rc out
    trap 'if [[ -n ${POLL_PID:-} ]]; then kill "$POLL_PID" 2>/dev/null || true; wait "$POLL_PID" 2>/dev/null || true; fi; if [[ -n ${SLEEP_PID:-} ]]; then kill "$SLEEP_PID" 2>/dev/null || true; wait "$SLEEP_PID" 2>/dev/null || true; fi; exit 0' TERM INT
    while :; do
        : >"$POLL_OUT"
        "${TIMEOUT_CMD[@]}" "$COORD_BIN" poll --config "$COORD_CONFIG" >>"$POLL_OUT" 2>&1 &
        POLL_PID=$!
        if wait "$POLL_PID"; then
            rc=0
        else
            rc=$?
        fi
        POLL_PID=
        out=$(cat "$POLL_OUT")
        cat "$POLL_OUT" >>"$RAW_LOG"
        if (( rc == 0 )); then
            log poll ok "exit=0" "-"
        elif [[ $out == *"outbox retry pending"* || $out == *"outbox has "*" queued pages"* ]]; then
            out=${out:0:160}
            log poll retry "exit=$rc output=$out" "-"
        else
            out=${out:0:160}
            log poll fail "exit=$rc output=$out" "-"
        fi
        sleep "$SOAK_POLL_SECONDS" &
        SLEEP_PID=$!
        wait "$SLEEP_PID" || true
        SLEEP_PID=
    done
}

start_coordinator() {
    ( coordinator_loop ) &
    COORD_PID=$!
    log coordinator ok "action=start pid=$COORD_PID" "-"
}

stop_coordinator() {
    local pid=${COORD_PID:-}
    [[ -n $pid ]] || return 0
    if kill -0 "$pid" 2>/dev/null; then
        kill -TERM "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        log coordinator ok "action=stop pid=$pid" "-"
    fi
    COORD_PID=
}

ensure_coordinator() {
    if [[ -n ${COORD_PID:-} ]] && kill -0 "$COORD_PID" 2>/dev/null; then
        return 0
    fi
    if [[ -n ${COORD_PID:-} ]]; then
        log coordinator fail "action=crash pid=$COORD_PID" "-"
        crashes=$((crashes + 1))
        COORD_PID=
        sleep "$SOAK_CRASH_DELAY"
    fi
    start_coordinator
}

periodic_restart() {
    local target=/board
    log coordinator ok "action=restart scheduled=1" "-"
    stop_coordinator
    sleep "$SOAK_CRASH_DELAY"
    start_coordinator
    sleep 3
    if (( FOLDER_READY == 1 )); then
        target=$FOLDER
    fi
    client_step restart_check "target=$target" ls --path "$target" || true
    restarts=$((restarts + 1))
}

run_iteration() {
    local iteration=$1 note data
    if ! client_step login "iter=$iteration" login; then
        return
    fi
    if (( FOLDER_READY == 0 )); then
        if client_step mkdir "iter=$iteration path=$FOLDER" mkdir --path "$FOLDER"; then
            FOLDER_READY=1
        fi
    fi
    note="$FOLDER/note-$iteration.txt"
    data="soak $RUN iteration $iteration at $(date +%s)"
    client_step write "iter=$iteration path=$note" write --path "$note" --data "$data" || true
    client_step chat "iter=$iteration path=$FOLDER" chat --path "$FOLDER" --text "$data" || true
    client_step history "iter=$iteration path=$FOLDER" history --path "$FOLDER" || true
    client_step ls "iter=$iteration path=$FOLDER" ls --path "$FOLDER" || true
    client_step cat "iter=$iteration path=$note" cat --path "$note" || true
}

balance_delta() {
    local start=$1 end=$2
    if [[ $start =~ ^[0-9]+$ && $end =~ ^[0-9]+$ ]]; then
        printf '%s' "$(( end - start ))"
    else
        printf 'unknown'
    fi
}

count_poll_errors() {
    awk -F'\t' -v run="$RUN" '$2 == "poll" && $3 == run && $5 == "fail" { count++ } END { print count + 0 }' "$SOAK_LOG"
}

count_poll_retries() {
    awk -F'\t' -v run="$RUN" '$2 == "poll" && $3 == run && $5 == "retry" { count++ } END { print count + 0 }' "$SOAK_LOG"
}

print_summary() {
    local elapsed=$(( $(date +%s) - START_EPOCH ))
    printf '\nsoak summary\n'
    printf 'run=%s\n' "$RUN"
    printf 'log=%s\n' "$SOAK_LOG"
    printf 'raw_log=%s\n' "$RAW_LOG"
    printf 'elapsed_seconds=%s\n' "$elapsed"
    printf 'elapsed_hours=%s\n' "$(( elapsed / 3600 ))"
    printf 'iterations=%s\n' "$ITERATIONS"
    printf 'command_successes=%s\n' "$successes"
    printf 'failures=%s\n' "$failures"
    printf 'crashes=%s\n' "$crashes"
    printf 'poll_errors=%s\n' "$poll_errors"
    printf 'poll_retries=%s\n' "$poll_retries"
    printf 'restarts=%s\n' "$restarts"
    printf 'client_balance_start_zat=%s\n' "${CLIENT_START:-unknown}"
    printf 'client_balance_end_zat=%s\n' "${CLIENT_END:-unknown}"
    printf 'client_balance_delta_zat=%s\n' "$(balance_delta "${CLIENT_START:-}" "${CLIENT_END:-}")"
    printf 'coordinator_balance_start_zat=%s\n' "${COORD_START:-unknown}"
    printf 'coordinator_balance_end_zat=%s\n' "${COORD_END:-unknown}"
    printf 'coordinator_balance_delta_zat=%s\n' "$(balance_delta "${COORD_START:-}" "${COORD_END:-}")"
    if (( failures + crashes + poll_errors > 0 )); then
        printf 'result=fail\n'
    else
        printf 'result=pass\n'
    fi
}

finish() {
    local code=$?
    trap - EXIT
    set +e
    stop_coordinator
    if (( STARTED == 1 && END_RECORDED == 0 )); then
        record_balance client end
        record_balance coordinator end
        END_RECORDED=1
        log run ok "phase=end elapsed=$(($(date +%s) - START_EPOCH)) failures=$failures" "-"
    fi
    poll_errors=$(count_poll_errors)
    poll_retries=$(count_poll_retries)
    if (( STARTED == 1 )); then
        print_summary
    fi
    if (( failures + crashes + poll_errors > 0 )); then
        exit 1
    fi
    exit "$code"
}

print_plan() {
    printf 'mode=dry-run\n'
    printf 'run=%s\n' "$RUN"
    printf 'coordinator_bin=%s\n' "$COORD_BIN"
    printf 'client_bin=%s\n' "$CLIENT_BIN"
    printf 'coordinator_config=%s\n' "$COORD_CONFIG"
    printf 'client_config=%s\n' "$CLIENT_CONFIG"
    printf 'client_home=%s\n' "$CLIENT_HOME"
    printf 'board=%s\n' "$SOAK_BOARD"
    printf 'hours=%s\n' "$SOAK_HOURS"
    printf 'seconds=%s\n' "$SOAK_SECONDS"
    printf 'poll_seconds=%s\n' "$SOAK_POLL_SECONDS"
    printf 'iteration_seconds=%s\n' "$SOAK_ITERATION_SECONDS"
    printf 'restart_seconds=%s\n' "$RESTART_SECONDS"
    printf 'folder=%s\n' "$FOLDER"
    printf 'log=%s\n' "$SOAK_LOG"
    printf 'raw_log=%s\n' "$RAW_LOG"
    printf 'command_timeout=%s\n' "$SOAK_COMMAND_TIMEOUT"
    printf 'crash_delay=%s\n' "$SOAK_CRASH_DELAY"
    printf 'status=dry-run-ok\n'
}

MODE=run
while (( $# > 0 )); do
    case $1 in
        --help | -h)
            usage
            exit 0
            ;;
        --dry-run)
            MODE=dry-run
            ;;
        *)
            usage >&2
            die "unknown argument: $1"
            ;;
    esac
    shift
done

COORD_CONFIG=${ZATBOARD_COORDINATOR_CONFIG:-}
CLIENT_CONFIG=${ZATBOARD_CLIENT_CONFIG:-}
COORD_BIN_VALUE=${ZATBOARD_COORDINATOR_BIN:-zatboard-coordinator}
CLIENT_BIN_VALUE=${ZATBOARD_BIN:-zatboard}
SOAK_HOURS=${SOAK_HOURS:-72}
SOAK_POLL_SECONDS=${SOAK_POLL_SECONDS:-30}
SOAK_ITERATION_SECONDS=${SOAK_ITERATION_SECONDS:-1800}
SOAK_RESTART_HOURS=${SOAK_RESTART_HOURS:-12}
SOAK_BOARD=${SOAK_BOARD:-}
SOAK_LOG=${SOAK_LOG:-soak.log}
SOAK_COMMAND_TIMEOUT=${SOAK_COMMAND_TIMEOUT:-600}
SOAK_CRASH_DELAY=${SOAK_CRASH_DELAY:-10}

validate_config ZATBOARD_COORDINATOR_CONFIG "$COORD_CONFIG"
validate_config ZATBOARD_CLIENT_CONFIG "$CLIENT_CONFIG"
[[ $(basename "$CLIENT_CONFIG") == client.conf ]] || die "ZATBOARD_CLIENT_CONFIG must name a client.conf file because the client reads \$ZATBOARD_HOME/client.conf"
validate_board "$SOAK_BOARD"
COORD_BIN=$(resolve_bin ZATBOARD_COORDINATOR_BIN "$COORD_BIN_VALUE")
CLIENT_BIN=$(resolve_bin ZATBOARD_BIN "$CLIENT_BIN_VALUE")
CLIENT_HOME=$(cd "$(dirname "$CLIENT_CONFIG")" && pwd)
export ZATBOARD_HOME=$CLIENT_HOME
validate_positive_int SOAK_POLL_SECONDS "$SOAK_POLL_SECONDS"
validate_positive_int SOAK_ITERATION_SECONDS "$SOAK_ITERATION_SECONDS"
validate_positive_int SOAK_COMMAND_TIMEOUT "$SOAK_COMMAND_TIMEOUT"
validate_nonnegative_int SOAK_CRASH_DELAY "$SOAK_CRASH_DELAY"
SOAK_SECONDS=$(hours_to_seconds SOAK_HOURS "$SOAK_HOURS")
[[ $SOAK_RESTART_HOURS =~ ^[0-9]+([.][0-9]+)?$ ]] || die "SOAK_RESTART_HOURS must be a decimal number of hours, got: $SOAK_RESTART_HOURS"
RESTART_SECONDS=$(awk -v value="$SOAK_RESTART_HOURS" 'BEGIN { printf "%d", value * 3600 }')

[[ -d $(dirname "$SOAK_LOG") ]] || die "SOAK_LOG directory does not exist: $(dirname "$SOAK_LOG")"
[[ ! -d $SOAK_LOG ]] || die "SOAK_LOG is a directory: $SOAK_LOG"
RAW_LOG="${SOAK_LOG}.raw"
POLL_OUT="${SOAK_LOG}.poll"
RUN="$(date -u +%Y%m%dt%H%M%Sz)-$$"
FOLDER="/board/soak-$RUN"
BOARD_ARGS=(--board "$SOAK_BOARD")
if command -v timeout >/dev/null 2>&1; then
    TIMEOUT_CMD=(timeout "$SOAK_COMMAND_TIMEOUT")
else
    TIMEOUT_CMD=()
    printf 'soak: timeout not found; commands run without a limit\n' >&2
fi

if [[ $MODE == dry-run ]]; then
    print_plan
    exit 0
fi

[[ -s $SOAK_LOG ]] || printf 'timestamp\tevent\trun\titeration\tstatus\tdetail\n' >>"$SOAK_LOG"

START_EPOCH=$(date +%s)
END_EPOCH=$(( START_EPOCH + SOAK_SECONDS ))
STARTED=0
END_RECORDED=0
COORD_PID=
ITERATIONS=0
FOLDER_READY=0
successes=0
failures=0
crashes=0
poll_errors=0
poll_retries=0
restarts=0
CLIENT_START=
CLIENT_END=
COORD_START=
COORD_END=

trap finish EXIT
STARTED=1
log run ok "phase=start board=$SOAK_BOARD hours=$SOAK_HOURS poll_seconds=$SOAK_POLL_SECONDS restart_seconds=$RESTART_SECONDS" "-"
record_balance client start
record_balance coordinator start

NEXT_ITERATION=$START_EPOCH
NEXT_RESTART=0
if (( RESTART_SECONDS > 0 )); then
    NEXT_RESTART=$(( START_EPOCH + RESTART_SECONDS ))
fi

while :; do
    now=$(date +%s)
    if (( now >= END_EPOCH )); then
        break
    fi
    ensure_coordinator
    if (( RESTART_SECONDS > 0 && now >= NEXT_RESTART )); then
        periodic_restart
        NEXT_RESTART=$(( NEXT_RESTART + RESTART_SECONDS ))
    fi
    now=$(date +%s)
    if (( now >= END_EPOCH )); then
        break
    fi
    if (( now >= NEXT_ITERATION )); then
        ITERATIONS=$(( ITERATIONS + 1 ))
        run_iteration "$ITERATIONS"
        NEXT_ITERATION=$(( $(date +%s) + SOAK_ITERATION_SECONDS ))
    fi
    sleep_target=$END_EPOCH
    if (( NEXT_ITERATION < sleep_target )); then
        sleep_target=$NEXT_ITERATION
    fi
    if (( RESTART_SECONDS > 0 && NEXT_RESTART < sleep_target )); then
        sleep_target=$NEXT_RESTART
    fi
    sleep_for=$(( sleep_target - $(date +%s) ))
    if (( sleep_for > 30 )); then
        sleep_for=30
    fi
    if (( sleep_for < 1 )); then
        sleep_for=1
    fi
    sleep "$sleep_for"
done

stop_coordinator
if (( END_RECORDED == 0 )); then
    record_balance client end
    record_balance coordinator end
    END_RECORDED=1
    log run ok "phase=end elapsed=$(($(date +%s) - START_EPOCH)) failures=$failures" "-"
fi
exit 0
