# What front_door.sh's steps share. Source it from a step: . "$FD_ROOT/lab/tests/front_door/lib.sh"
# It is not a step: front_door.sh runs NN-*.sh alone.
#   fd_run NAME WANT CMD…    runs CMD with no standard input; keeps its standard output in
#                            $FD_OUT/NAME.out and its standard error in NAME.err; ok when its
#                            status is WANT
#   fd_has NAME out|err ERE WHAT   ok when NAME.out (or .err) has a line matching ERE
#   fd_lacks NAME out|err ERE WHAT ok when it has none
#   fd_json NAME FILTER WHAT ok when jq -e FILTER holds of NAME.out
#   fd_ok WHAT, fd_fail WHAT one line each
#   fd_token FILE            a token file this step made, looked for in every output at the end
#   fd_end                   ends the step: 0 when nothing failed, else 1
fd_failed=0
fd_ok() { echo "ok $*"; }
fd_fail() { echo "FAIL $*"; fd_failed=$((fd_failed + 1)); }
fd_token() { echo "$1" >> "$FD_TOKENS"; }
fd_run() {
  local name="$1" want="$2" got=0; shift 2
  "$@" > "$FD_OUT/$name.out" 2> "$FD_OUT/$name.err" < /dev/null || got=$?
  if [ "$got" = "$want" ]; then fd_ok "$name: status $got"; else fd_fail "$name: status $got, not $want: $(head -c 400 "$FD_OUT/$name.err")"; fi
}
fd_has() {
  if grep -Eq -- "$3" "$FD_OUT/$1.$2"; then fd_ok "$1: $4"; else fd_fail "$1: $4: no line matches $3"; fi
}
fd_lacks() {
  if grep -Eq -- "$3" "$FD_OUT/$1.$2"; then fd_fail "$1: $4: a line matches $3"; else fd_ok "$1: $4"; fi
}
fd_json() {
  if jq -e "$2" "$FD_OUT/$1.out" > /dev/null 2>&1; then fd_ok "$1: $3"; else fd_fail "$1: $3: jq -e '$2' does not hold"; fi
}
fd_end() { [ "$fd_failed" = 0 ]; exit $?; }
