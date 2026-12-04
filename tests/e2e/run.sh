#!/usr/bin/env bash
# End-to-end checks for the 2027-Q1 code-intelligence and ops features, run
# against the real binary, the real wasm parsers and real git repositories:
#
#   1. cross-layer edges  — Spring MVC routes to handlers, a Dubbo provider
#                           and consumer matched across a boundary, a MyBatis
#                           mapper to its SQL and the table it reads
#   2. affected           — the tests a change reaches, what `--safe` widens
#                           to, and what `--seeds` feeds a loop
#   3. --report           — the Markdown the CI templates paste into a pull
#                           request, including the empty-output contract they
#                           switch sections on
#   4. rollouts           — a Kubernetes export imported onto the workload a
#                           manifest declares, and `deployed` answering by
#                           workload, revision and rollout key
#   5. a served graph     — the same import into a database `drsg serve`
#                           holds: `ops deploys --server`, the raw
#                           `POST /ops/deploys` a deploy job's curl sends,
#                           and a generic record for a VM nothing declares
#
# Nothing here is mocked. The fixture is digested by whatever plugins the
# store holds, so a plugin release that drops an edge fails this script —
# which is the point: the unit tests cover the renderers, this covers the
# claim. It is deliberately not part of `just gate`: it needs the plugin
# store and several seconds, and the gate mirrors CI.
#
# Needs: a built drsg (DRSG_BIN, else ./target/debug/drsg), git and curl.
#
# The patterns below are Markdown, and Markdown spells code with backticks, so
# single quotes are load-bearing here rather than an oversight.
# shellcheck disable=SC2016
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)
drsg=${DRSG_BIN:-$root/target/debug/drsg}

if [ ! -x "$drsg" ]; then
    echo "e2e: no executable drsg at $drsg — run 'cargo build -p drsg', or set DRSG_BIN" >&2
    exit 2
fi
for tool in git curl; do
    command -v "$tool" >/dev/null 2>&1 || { echo "e2e: needs $tool on PATH" >&2; exit 2; }
done

work=$(mktemp -d "${TMPDIR:-/tmp}/drsg-e2e.XXXXXX")
served=
trap '[ -z "$served" ] || kill "$served" 2>/dev/null; rm -rf "$work"' EXIT

# drsg's own daily log defaults to ./logs: inside the fixture it would be a
# changed file of its own, and `affected` reads changed files.
export DRSG_LOG_DIR="$work/logs"
# The web tests' rule, for the same reason they have it: a token in the
# environment changes what the binary does.
unset DRSG_TOKEN

repo=$work/repo
out=$work/out
db=$work/graph.drsg
mkdir -p "$repo" "$out"
cp -R "$here/fixture/." "$repo"
cd "$repo"
git init -q -b main
git add -A
git -c user.email=fixture@example.invalid -c user.name=fixture commit -q -m "the fixture"

digest() {
    "$drsg" --db "$db" digest . --apply --code-only --no-embed --no-git --plane e2e \
        > "$out/digest.log" 2>&1 ||
        { echo "e2e: the digest failed"; sed -n '1,40p' "$out/digest.log"; exit 1; }
}
commit() { git add -A && git -c user.email=fixture@example.invalid -c user.name=fixture commit -q -m "$1"; }

checks=0
failed=0
layer_failed=0

say() { printf '\n%s\n' "$1"; }
ok() { checks=$((checks + 1)); printf '  ok    %s\n' "$1"; }
no() {
    checks=$((checks + 1))
    failed=$((failed + 1))
    printf '  FAIL  %s\n        %s\n' "$1" "$2"
    sed -n '1,24p' "$out/$3" | sed 's/^/        | /'
}

# Run a verb into a file. The plane is the same for every call here.
verb() {
    local file=$1
    shift
    if ! "$drsg" --db "$db" "$@" --plane e2e > "$out/$file" 2> "$out/$file.err"; then
        checks=$((checks + 1))
        failed=$((failed + 1))
        printf '  FAIL  `%s` exited non-zero\n' "$*"
        sed -n '1,12p' "$out/$file.err" | sed 's/^/        | /'
    fi
}

want() { # want <label> <ere> <file>
    if grep -Eq -- "$2" "$out/$3"; then ok "$1"; else no "$1" "no match for: $2" "$3"; fi
}
lack() { # lack <label> <ere> <file> — the negative half of a claim
    if grep -Eq -- "$2" "$out/$3"; then no "$1" "matched what it must not: $2" "$3"; else ok "$1"; fi
}
void() { # void <label> <file> — the empty-output contract the templates switch on
    if [ -s "$out/$1.f" ]; then no "$2" "wanted nothing at all, got $(wc -c < "$out/$1.f") byte(s)" "$1.f"; else ok "$2"; fi
}
# grep matches one line at a time, so an "A above B" claim is two matches and
# a comparison, never one pattern.
order() { # order <label> <ere above> <ere below> <file>
    local a b
    a=$(grep -nE -- "$2" "$out/$4" | head -1 | cut -d: -f1)
    b=$(grep -nE -- "$3" "$out/$4" | head -1 | cut -d: -f1)
    if [ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ]; then
        ok "$1"
    else
        no "$1" "wanted '$2' above '$3', matched lines ${a:-none} and ${b:-none}" "$4"
    fi
}

digest
printf 'e2e: %s\n' "$("$drsg" --version)"
printf '     %s\n' "$(grep -o 'applied: .*' "$out/digest.log" || echo 'digested')"

# ---------------------------------------------------------------------------
say "1. cross-layer edges — one request, three frameworks"
before=$failed

verb http.txt wire /
want "Spring MVC: a GET route reaches its handler" 'serves +GET +com\.acme\.OrderController\.byId' http.txt
want "Spring MVC: and a POST route its own" 'serves +POST +com\.acme\.OrderController\.place' http.txt
want "the path keeps its variable as a shape, not a name" 'path +/orders/\{\}' http.txt

verb dubbo.txt wire com.acme.Checkout
want "Dubbo: the consumer's ask is an address, not a method" 'path +com\.acme\.OrderService:orders:1\.0\.0' dubbo.txt
want "Dubbo: the provider serves that address" 'serves +DUBBO +com\.acme\.OrderServiceImpl' dubbo.txt
want "Dubbo: and the consumer is matched to it" 'requests +DUBBO +com\.acme\.Checkout' dubbo.txt

verb iface.txt wire com.acme.OrderService
want "the interface itself states no route — identity is on the two halves" 'states no route' iface.txt

verb mapper.txt context com.acme.OrderMapper.findById
want "MyBatis: the mapper method is implemented from outside Java" '^IMPLEMENTS' mapper.txt
want "MyBatis: by the statement in the XML beside it" 'OrderMapper\.xml#findById +Statement' mapper.txt

verb sql.txt context 'OrderMapper.xml#findById'
want "MyBatis: the statement reads the table its SQL names" 'READS' sql.txt
want "MyBatis: and the columns it selects on" 'orders\.(id|sku) +Column' sql.txt

verb cross.txt trace com.acme.OrderController.byId com.acme.OrderMapper.findById
want "HTTP handler to SQL in one trace: through the Dubbo provider" '\-> com\.acme\.OrderServiceImpl\.find' cross.txt
want "HTTP handler to SQL in one trace: and into the mapper" '\-> com\.acme\.OrderMapper\.findById' cross.txt

layer_failed=$((failed - before))

# ---------------------------------------------------------------------------
say "2. affected — the tests a change reaches"

verb clean.txt affected
want "a clean tree starts from nothing and says so" 'no changed declaration to start from' clean.txt

# Edit the body of `total`, leaving its extent alone.
python3 - <<'PY'
import pathlib
p = pathlib.Path("engine/src/lib.rs")
s = p.read_text()
old, new = "        sum += *item;", "        sum = sum + *item;"
assert s.count(old) == 1, "the fixture moved under the e2e"
p.write_text(s.replace(old, new))
PY

verb dirty.txt affected
want "an uncommitted edit is read against HEAD" 'the working tree against HEAD — 1 file' dirty.txt
want "the test one hop away is named" 'an_empty_slice_totals_zero +\[CALLS\]' dirty.txt
want "and the one two hops away, through the helper" 'a_summary_counts_and_sums +\[CALLS\]' dirty.txt
want "two, and no more" 'affected tests: 2 in 1 file' dirty.txt
lack "a test that reaches nothing changed stays out" 'a_name_is_shouted' dirty.txt
lack "and so does one whose only call is inside a macro" 'a_macro_is_the_only_caller' dirty.txt
want "a plane behind the working tree says so before it answers" 'the plane is behind this working tree' dirty.txt

verb safe.txt affected --safe
want "--safe widens to the package the change touched" 'affected tests: 5 in 1 file' safe.txt
want "which is how the macro-only test is recovered" 'a_macro_is_the_only_caller +\[in a changed package\]' safe.txt
want "and it says which are reached and which are swept in" 'widened: 2 reached a change, 3 more' safe.txt

verb seeds.txt affected --seeds
want "--seeds is one key per line and nothing else" '^engine::total$' seeds.txt
lack "no prose a loop would have to strip" 'affected tests|note:' seeds.txt

commit "edit total"
digest

verb vs.txt affected --vs HEAD~1
want "a committed change is read with --vs, as CI does" 'affected tests: 2 in 1 file' vs.txt
lack "and a plane digested at HEAD raises no staleness warning" 'the plane is behind' vs.txt

# ---------------------------------------------------------------------------
say "3. --report — what a pull request is given"

verb set.md affected --vs HEAD~1 --report
want "the set is a section a reviewer can read" '^### Tests this change reaches' set.md
want "with the count and the bound it was found under" '^\*\*2\*\* in 1 file\(s\), from 1 of 1 changed declaration' set.md
want "each file folds away" '<details><summary><code>engine/src/lib\.rs</code>' set.md
want "and each test says why it is here" '^\| `engine::tests::an_empty_slice_totals_zero` \| CALLS \|' set.md
want "the honesty note survives as a block quote" '^> note: recorded edges only' set.md

verb radius.md impact engine::total --depth 3 --report
want "a radius is a section per symbol" '^#### `engine::total`' radius.md
want "counted by distance, nearest named" '^\| depth \| reaching \| nearest \|' radius.md

verb routes.md wire com.acme.OrderController.byId --report
want "a route table carries both sides" '^\| method \| path \| serves \| asked by \|' routes.md
want "and an HTTP route is found from the handler a change named" '^\| GET \| `/orders/\{\}`' routes.md

# The empty-output contract: the templates decide whether a section exists by
# testing the file, never by matching prose.
"$drsg" --db "$db" impact com.acme.OrderController.byId --plane e2e --report > "$out/unreached.f" 2>/dev/null
void unreached "a symbol nothing reaches earns no section at all"
"$drsg" --db "$db" wire engine::total --plane e2e --report > "$out/routeless.f" 2>/dev/null
void routeless "a symbol on no route earns no section at all"
"$drsg" --db "$db" wire com.acme.OrderServiceImpl.find --plane e2e --report > "$out/method.f" 2>/dev/null
void method "a Dubbo route is stated by the type, so a method seed finds none"
# Which is why the templates ask about what contains a seed as well. The same
# key, one segment shorter, is the type that states the service.
verb held.md wire com.acme.OrderServiceImpl --report
want "and the type that contains it states one" '^\| DUBBO \| `com\.acme\.OrderService:orders:1\.0\.0`' held.md
git stash -q
"$drsg" --db "$db" affected --plane e2e --report > "$out/nochange.f" 2>/dev/null
void nochange "and a change naming no declaration earns no report"
git stash pop -q 2>/dev/null || true

# The loop both templates run: seeds out, a radius per seed back, and routes
# for each seed *and what contains it* — the fallback above, written here the
# way ci/github/action.yml and ci/gitlab/drsg-impact.yml write it.
loop() { # loop <rev> <prefix>
    "$drsg" --db "$db" affected --plane e2e --vs "$1" --seeds > "$out/$2-seeds.txt" 2>/dev/null
    sed -E 's/(::|\.)[^:.]+$//' "$out/$2-seeds.txt" | cat - "$out/$2-seeds.txt" |
        sed '/^$/d' | sort -u > "$out/$2-routed.txt"
    : > "$out/$2-radius.md"
    : > "$out/$2-routes.f"
    while read -r seed; do
        [ -n "$seed" ] || continue
        "$drsg" --db "$db" impact "$seed" --plane e2e --depth 3 --report >> "$out/$2-radius.md" 2>/dev/null
    done < "$out/$2-seeds.txt"
    while read -r key; do
        [ -n "$key" ] || continue
        "$drsg" --db "$db" wire "$key" --plane e2e --report >> "$out/$2-routes.f" 2>/dev/null
    done < "$out/$2-routed.txt"
}

loop HEAD~1 loop
want "the seed loop renders a radius for each changed declaration" '^#### `engine::total`' loop-radius.md
want "and asks about what contains each seed as well" '^engine$' loop-routed.txt
void loop-routes "while a Rust change on no route still adds nothing"

cat "$out/set.md" "$out/loop-radius.md" > "$out/report.md"
order "the sections compose: the set's ### above the radius' ####" \
    '^### Tests this change reaches' '^#### `engine::total`' report.md

# A changed Java method: the seed states no route, its type states the Dubbo
# service, and the report is supposed to carry it. This is the whole reason
# the container is asked about.
python3 - <<'PY'
import pathlib
p = pathlib.Path("src/main/java/com/acme/OrderServiceImpl.java")
s = p.read_text()
old, new = "return mapper.findById(id);", "return mapper.findById(id.trim());"
assert s.count(old) == 1, "the fixture moved under the e2e"
p.write_text(s.replace(old, new))
PY
commit "edit the dubbo provider"
digest
loop HEAD~1 java
want "a changed Java method is the seed" '^com\.acme\.OrderServiceImpl\.find$' java-seeds.txt
want "and the type it sits in is asked about too" '^com\.acme\.OrderServiceImpl$' java-routed.txt
want "so the Dubbo service reaches the report after all" '^\| DUBBO \| `com\.acme\.OrderService:orders:1\.0\.0`' java-routes.f
want "with the provider and the consumer either side of it" '\| `com\.acme\.OrderServiceImpl` \| `com\.acme\.Checkout` \|' java-routes.f

# ---------------------------------------------------------------------------
say "4. rollouts — which commit each deploy shipped"

# A repository of its own: three commits and the manifest that declares the
# workload, so the code, history and ops planes are all real.
deploy=$work/deploy
mkdir -p "$deploy/k8s"
cd "$deploy"
cat > k8s/api.yaml <<'YAML'
apiVersion: apps/v1
kind: Deployment
metadata:
  name: api
  namespace: shop
spec:
  template:
    spec:
      containers:
        - name: api
          image: ghcr.io/acme/api:latest
YAML
echo 'fn main() {}' > main.rs
# Fixed dates make the shas fixed: a short sha that came out all digits would
# be read as a version tag, which names no revision, and fail a run at random.
export GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z
git init -q -b main
commit "one"
echo '// two' >> main.rs
commit "two"
echo '// three' >> main.rs
commit "three"
c1=$(git rev-parse --short=7 HEAD~2)
c2=$(git rev-parse --short=7 HEAD~1)
c3=$(git rev-parse --short=7 HEAD)

"$drsg" --db "$db" digest . --apply --code-only --no-embed --plane rollout \
    > "$out/rollout-digest.log" 2>&1 ||
    { echo "e2e: the history digest failed"; sed -n '1,40p' "$out/rollout-digest.log"; exit 1; }
"$drsg" --db "$db" digest k8s --handler k8s --apply --no-embed --no-git --plane rollout \
    > "$out/rollout-ops.log" 2>&1 ||
    { echo "e2e: the manifest digest failed"; sed -n '1,40p' "$out/rollout-ops.log"; exit 1; }

# `kubectl get rs -o json`, as one Deployment leaves it after four rollouts:
# three forward, then back to the second commit. The tag carries the commit.
rs() { # rs <hash> <revision> <sha> <replicas>
    printf '{"kind":"ReplicaSet","metadata":{"name":"api-%s","namespace":"shop",' "$1"
    printf '"annotations":{"deployment.kubernetes.io/revision":"%s"},' "$2"
    printf '"labels":{"pod-template-hash":"%s"},' "$1"
    printf '"ownerReferences":[{"kind":"Deployment","name":"api","controller":true}]},'
    printf '"spec":{"replicas":%s,"template":{"spec":{"containers":[{"image":"ghcr.io/acme/api:sha-%s"}]}}},' "$4" "$3"
    printf '"status":{"readyReplicas":%s}}' "$4"
}
{
    printf '{"kind":"List","items":['
    rs a 1 "$c1" 0; printf ','; rs b 2 "$c2" 0; printf ','; rs c 3 "$c3" 0; printf ','; rs d 4 "$c2" 1
    printf ']}'
} > "$work/rollouts.json"

# The plane is not e2e here, so `verb` does not fit.
dep() { # dep <file> <args…>
    local file=$1
    shift
    if ! "$drsg" --db "$db" "$@" --plane rollout > "$out/$file" 2> "$out/$file.err"; then
        no "\`$*\` exited non-zero" "see stderr" "$file.err"
    fi
}
import=(ops deploys --from "$work/rollouts.json" --format k8s --env prod)

dep dry.txt "${import[@]}"
want "an export is read as one rollout per ReplicaSet" '4 rollout\(s\) in 4 object\(s\)' dry.txt
want "each onto the workload the manifest declares" '4 onto a workload this tree declares' dry.txt
want "the commit comes from the image tag" '0 stated by the source, 4 from an image tag' dry.txt
want "and each rollout supersedes the one before it" '3 SUPERSEDES edge\(s\)' dry.txt
want "without --apply nothing is written" '^dry run' dry.txt

dep applied.txt "${import[@]}" --apply
want "--apply writes the rollouts and their images" 'wrote 7 node\(s\), 11 edge\(s\)' applied.txt

dep workload.txt deployed shop/Deployment/api
want "a workload lists its rollouts by chain" '^    k8s/prod/shop/Deployment/api$' workload.txt
order "newest first" '#4 +succeeded' '#3 ' workload.txt
want "a rollout back to an older commit is a rollback" 'rollback: 1 commit\(s\) of #3 undone' workload.txt
want "a forward one counts what it added" '\+1 commit\(s\) since #2' workload.txt
want "the oldest one seen ships what is unstated" 'supersedes nothing this plane recorded' workload.txt
want "and the chain says it is a lower bound" 'the chain is a lower bound' workload.txt

dep undone.txt deployed "$c3"
want "a revision names the rollout that first carried it" 'k8s/prod/shop/Deployment/api +#3' undone.txt
want "and says when the newest no longer does" 'not carried by the newest, #4: rolled back' undone.txt

dep kept.txt deployed "$c1"
want "a revision under the rollback is still carried" 'still carried by the newest, #4' kept.txt

dep one.txt deployed deploy/k8s/prod/shop/Deployment/api/3-c
want "a rollout key answers as that rollout" '^DeployEvent deploy/k8s/prod/shop/Deployment/api/3-c$' one.txt
want "with what replaced it" 'superseded by #4' one.txt
want "and its image, once" "^  images: ghcr\.io/acme/api:sha-$c3\$" one.txt

dep again.txt "${import[@]}" --apply
want "the same export imported twice writes nothing" '^ops: no new node or edge' again.txt
want "and says why" '11 edge\(s\) already recorded' again.txt
dep after.txt deployed shop/Deployment/api
if [ "$(grep -c '#4 ' "$out/after.txt")" -eq 1 ]; then
    ok "so a rollout is listed once after it"
else
    no "so a rollout is listed once after it" "#4 appears $(grep -c '#4 ' "$out/after.txt") times" after.txt
fi

# ---------------------------------------------------------------------------
say "5. a served graph"

# A running server holds the database locked, which is why a deploy job hands
# its export to the server rather than to `--db`.
token=e2e-token
port=$((20000 + RANDOM % 20000))
url=http://127.0.0.1:$port
DRSG_TOKEN=$token "$drsg" serve --db "$db" --addr "127.0.0.1:$port" > "$out/serve.log" 2>&1 &
served=$!
for _ in $(seq 100); do
    curl -fs "$url/health" > /dev/null 2>&1 && break
    kill -0 "$served" 2>/dev/null || { echo "e2e: drsg serve exited"; sed -n '1,40p' "$out/serve.log"; exit 1; }
    sleep 0.1
done
curl -fs "$url/health" > /dev/null || { echo "e2e: drsg serve never answered on $url"; exit 1; }

# A fifth rollout, forward to the newest commit.
{
    printf '{"kind":"List","items":['
    rs a 1 "$c1" 0; printf ','; rs b 2 "$c2" 0; printf ','; rs c 3 "$c3" 0; printf ','
    rs d 4 "$c2" 0; printf ','; rs e 5 "$c3" 1
    printf ']}'
} > "$work/rollouts-5.json"
fifth=(ops deploys --from "$work/rollouts-5.json" --format k8s --env prod --plane rollout)

DRSG_TOKEN=$token "$drsg" "${fifth[@]}" --server "$url" --apply \
    > "$out/served.txt" 2> "$out/served.txt.err" ||
    no "\`ops deploys --server\` exited non-zero" "see stderr" served.txt.err
want "--server imports through the running drsg" '^deploys: 5 rollout\(s\) in 5 object\(s\)' served.txt
want "and writes only the rollout it had not seen" '^ops: wrote 1 node\(s\)' served.txt

post() { # post <file> <token> <query> — the body is the fifth export
    curl -s -o "$out/$1" -w '%{http_code}' -H "Authorization: Bearer $2" \
        --data-binary @"$work/rollouts-5.json" "$url/ops/deploys?$3"
}
k8s=format=k8s\&environment=prod\&apply=true
status=$(post curl.json "$token" "plane=rollout&$k8s")
if [ "$status" = 200 ]; then ok "POST /ops/deploys takes the raw export"; else no "POST /ops/deploys takes the raw export" "HTTP $status" curl.json; fi
want "and the same export again writes nothing" 'ops: no new node or edge' curl.json
status=$(post denied.txt wrong "plane=rollout&$k8s")
if [ "$status" = 401 ]; then ok "a wrong token is a 401"; else no "a wrong token is a 401" "HTTP $status" denied.txt; fi
status=$(post ghost.txt "$token" "plane=ghost&$k8s")
if [ "$status" = 422 ]; then ok "a code plane the database lacks is a 422"; else no "a code plane the database lacks is a 422" "HTTP $status" ghost.txt; fi
want "naming the plane" 'ghost' ghost.txt

# A VM no manifest declares, reported by the pipeline's own record.
printf '{"id": 7, "workload": "vm/billing", "environment": "prod", "commit": "%s", "status": "success"}\n' \
    "$c3" > "$work/vm.json"
status=$(curl -s -o "$out/generic.json" -w '%{http_code}' -H "Authorization: Bearer $token" \
    --data-binary @"$work/vm.json" "$url/ops/deploys?plane=rollout&format=generic&apply=true")
if [ "$status" = 200 ]; then ok "a generic record is taken"; else no "a generic record is taken" "HTTP $status" generic.json; fi
want "and mints the workload it reports" '1 workload\(s\) no manifest declares, minted' generic.json

kill "$served"
wait "$served" 2>/dev/null || true
served=
dep served-after.txt deployed shop/Deployment/api
want "what the server wrote is in the database it held" '#5 +succeeded' served-after.txt
dep vm.txt deployed vm/billing
want "a reported workload lists its rollouts" '^    generic/prod/vm/billing$' vm.txt
want "with the commit its record named" "#7 +succeeded" vm.txt

# ---------------------------------------------------------------------------
printf '\n%d check(s), %d failed\n' "$checks" "$failed"
if [ "$layer_failed" -gt 0 ]; then
    cat >&2 <<'HINT'

The cross-layer section is the one that depends on plugin releases. If it is
the only one failing, the store may hold an older build than the catalog pins:
  drsg plugin install java xml
HINT
fi
[ "$failed" -eq 0 ] || exit 1
