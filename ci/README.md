# The pull-request impact report

What a diff does not show: which tests reach the change, what calls the
declarations it touched, and which routes sit above them. Both templates
digest the checkout into a code graph and ask the same three verbs for it.

A route is asked about twice: once for each changed declaration, once for what
contains it. Frameworks disagree about which of the two states a route — Spring
MVC marks the handler method, Dubbo the type that exports the service — and a
changed declaration is usually a method, so asking only about the seed would
show HTTP routes and silently never an RPC service.

A digest is seconds, not minutes — 111k lines of this repository take 2.9s on
one core — so neither template caches a graph. The graph is built at the head
commit of every run, which is also why the answer can never be stale. Only the
parser plugins are cached, because they are downloaded rather than computed.

No model is involved and no API key is needed: the parsers are sandboxed wasm
components, and `--code-only` leaves the documents beside the code out.

## GitHub Actions

```yaml
name: impact
on: pull_request

permissions:
  contents: read
  pull-requests: write          # drop this and the report is the job summary only

jobs:
  impact:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: wangyingsm/dr-strange/ci/github@v2.35.0
        with:
          plugins: rust         # only the languages this repository holds
```

| input | default | what it does |
|---|---|---|
| `plane` | `ci` | the plane the checkout is digested into; only this job reads it |
| `plugins` | the eight languages | space-separated parser plugins; naming only yours is faster on a cold cache |
| `base` | the pull request's base commit | the revision the change is measured from — required on a `push` event |
| `depth` | `3` | hops of incoming edges walked from each changed declaration (1..=6) |
| `safe` | `false` | add every test under the packages the change touched, reached or not |
| `max-symbols` | `10` | how many changed declarations get a radius and a route section of their own (their containing types are asked about too); the test set is always complete |
| `comment` | `true` | keep one pull-request comment up to date, editing it on every push |
| `token` | `github.token` | needs `pull-requests: write` for that comment |
| `version` | `latest` | the drsg release to install |

Outputs: `report` (the Markdown file's path, empty when the change named no
declaration) and `tests` (how many tests it reaches), so a later step can gate
on the number or run exactly that set.

A pull request from a fork gets a read-only token. The comment step says so
and leaves the job green; the report is in the job summary either way.

## GitLab CI

```yaml
include:
  - remote: 'https://raw.githubusercontent.com/wangyingsm/dr-strange/v2.35.0/ci/gitlab/drsg-impact.yml'

drsg-impact:
  variables:
    DRSG_PLUGINS: go py
```

The variables are the inputs above, as `DRSG_PLANE`, `DRSG_PLUGINS`,
`DRSG_DEPTH`, `DRSG_SAFE`, `DRSG_MAX_SYMBOLS` and `DRSG_VERSION`. The job
reads `CI_MERGE_REQUEST_DIFF_BASE_SHA` for the base, sets `GIT_DEPTH: 0`
because the report compares two revisions, and writes `drsg-report.md` as an
artifact.

To have it post a note on the merge request, add a project access token with
the `api` scope as a `DRSG_MR_TOKEN` CI variable — `CI_JOB_TOKEN` cannot write
notes. Without one the job says so and keeps the artifact.

## Running it yourself

The templates are shell, not magic. The same report, locally:

```sh
drsg digest . --apply --code-only --no-embed --no-git --plane ci
drsg affected --plane ci --vs origin/main --report
drsg affected --plane ci --vs origin/main --seeds |
  while read -r sym; do drsg impact "$sym" --plane ci --report; done
```

`--report` renders a verb's answer as Markdown, and prints **nothing at all**
when there is nothing to report — a symbol nothing reaches, a declaration on
no route, a change that named no declaration. That is what lets a template
decide whether a section belongs by testing a file for emptiness, rather than
by matching prose that may be reworded.

`--seeds` prints the keys of the declarations the change touched, one per line
and nothing else, which is what the loops above read.

## What the report does not claim

Every section states its own bounds, and the bound is always the same one: a
recorded edge is a lower bound on what calls what. A test that reaches the
change only through dynamic dispatch has no edge to be found by, so it is
missing from the set. `safe` is the answer where a miss costs more than the
time — it adds every test under the packages the change touched, reached or
not.

A plugin the job did not install is a language the graph does not hold, and a
file nothing parsed contributes no declaration. The `affected` section says
how many of the changed files it could place.

# Reporting a rollout

The other half of a pipeline: after a deploy job, hand drsg the record of what
was rolled out, so `deployed` can answer which commit is running where. A
running `drsg serve` holds its database locked, so the record goes to the
server rather than to a `--db`:

```sh
curl -fsS --data-binary @export.json \
  -H "Authorization: Bearer $DRSG_TOKEN" \
  "$DRSG_URL/ops/deploys?plane=shop&format=k8s&environment=prod&apply=true"
```

That is the whole integration: no drsg binary on the runner, no template to
include. The body is the export exactly as the source printed it; the query
string carries what the export does not say. The answer is JSON whose `text` is
what `drsg ops deploys` prints. Leave out `apply=true` for a dry run.

| parameter | |
|---|---|
| `plane` | the code plane; the rollouts land in `<plane>_ops` beside it. A plane the server does not hold is refused (422) rather than created |
| `format` | `k8s`, `github`, `gitlab` or `generic` — whose record the body is |
| `environment` | `k8s` only, and required there: a cluster export does not name its environment |
| `project` | `gitlab` only, and required there: `group/name` |
| `workload` | `github`/`gitlab` only: `<ns>/<kind>/<name>`, since a forge deployment names none |
| `apply` | `true` to write; left out or `false`, a dry run |

The token needs write access. A refusal is a 400 (the request: a missing
environment, a body that is not that format, a misspelt parameter), a 401 (the
token) or a 422 (the store: an unknown plane), each with the reason as the
body, so `curl -f` fails the step and the log says why.

Importing is idempotent: every rollout is keyed by its source's own identity,
so the same export sent twice writes nothing the second time, and a rollout
whose status changed since — `in_progress`, then `succeeded` — takes the new
one, while an `unknown` never replaces a status already known.
That is what makes it safe to send the whole recent list on every run rather
than working out which rollout is new.

Where drsg is installed on the runner, `drsg ops deploys --from export.json
--format k8s --env prod --plane shop --server "$DRSG_URL" --apply` is the same
call, and prints the same text.

## Kubernetes, from any CI

A cluster's own record is its ReplicaSets, so this works from whatever runs the
deploy — the step needs only `kubectl` access to the namespace, which the
deploy step already has:

```sh
kubectl rollout status deployment/api -n shop
kubectl get rs -n shop -o json |
  curl -fsS --data-binary @- -H "Authorization: Bearer $DRSG_TOKEN" \
    "$DRSG_URL/ops/deploys?plane=shop&format=k8s&environment=prod&apply=true"
```

The commit comes from the image tag — `sha-<commit>`, `git-<commit>` or the
bare hex, seven characters at least — so tag images with the commit they were
built from. A version tag (`v1.2.3`, `17`) names no commit, and its rollout is
recorded without one.

## GitHub Actions

GitHub's own deployment record. The GraphQL answer carries each deployment's
statuses; the REST list (`gh api repos/OWNER/REPO/deployments`) is also read,
but says nothing about how a deployment ended.

```yaml
  report-rollout:
    needs: deploy
    runs-on: ubuntu-latest
    permissions:
      deployments: read
    steps:
      - env:
          GH_TOKEN: ${{ github.token }}
          DRSG_URL: ${{ vars.DRSG_URL }}
          DRSG_TOKEN: ${{ secrets.DRSG_TOKEN }}
          QUERY: >-
            query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) {
            nameWithOwner deployments(last: 100) { nodes { databaseId commitOid environment
            createdAt description state statuses(first: 20) { nodes { state } } } } } }
        run: |
          gh api graphql -F owner="${{ github.repository_owner }}" \
            -F name="${{ github.event.repository.name }}" -f query="$QUERY" |
          curl -fsS --data-binary @- -H "Authorization: Bearer $DRSG_TOKEN" \
            "$DRSG_URL/ops/deploys?plane=shop&format=github&workload=shop/Deployment/api&apply=true"
```

## GitLab CI

GitLab's deployment record, read with a project access token holding
`read_api` (`CI_JOB_TOKEN` cannot list deployments):

```yaml
report-rollout:
  stage: .post
  needs: [deploy]
  image: curlimages/curl
  script:
    - >
      curl -fsS -H "PRIVATE-TOKEN: $DRSG_GITLAB_TOKEN"
      "$CI_API_V4_URL/projects/$CI_PROJECT_ID/deployments?order_by=id&sort=desc&per_page=100" |
      curl -fsS --data-binary @- -H "Authorization: Bearer $DRSG_TOKEN"
      "$DRSG_URL/ops/deploys?plane=shop&format=gitlab&project=$CI_PROJECT_PATH&apply=true"
```

## Jenkins, and every other CI

A CI server is not itself a record of rollouts drsg reads: Jenkins, Drone,
Woodpecker, Buildkite, Tekton and Concourse each run the deploy, but what
was deployed is stated by the target — the cluster's ReplicaSets, or the
forge's deployment API. So the step is the Kubernetes one above, or the
GitHub/GitLab one where the forge records deployments, written in that CI's
own syntax. In a Jenkinsfile:

```groovy
stage('Report rollout') {
  steps {
    withCredentials([string(credentialsId: 'drsg-token', variable: 'DRSG_TOKEN')]) {
      sh '''
        kubectl get rs -n shop -o json |
          curl -fsS --data-binary @- -H "Authorization: Bearer $DRSG_TOKEN" \
            "$DRSG_URL/ops/deploys?plane=shop&format=k8s&environment=prod&apply=true"
      '''
    }
  }
}
```

A target that keeps no record of its own has none of these to export; the
pipeline writes one, below.

## A target that keeps no record: `generic`

A VM a script copies a binary to, a service a job restarts — nothing records
those rollouts except the pipeline that made them, so the pipeline writes the
record itself, one JSON object per rollout:

```json
{"id": 412, "workload": "vm/billing", "environment": "prod",
 "commit": "9f2c1b7", "status": "succeeded", "at": "2026-12-04T10:00:00Z"}
```

| field | |
|---|---|
| `id` | required: the rollout's identity in this pipeline — a build number, a pipeline id. A number also orders the rollouts |
| `workload` | required: what was deployed. Where no manifest declares it, the workload is created, marked `origin: reported`, so `drsg deployed vm/billing` lists its rollouts |
| `environment` | required: where |
| `commit` | the commit deployed; without it, the image tag is read as for `k8s` |
| `status` | `succeeded`, `failed`, `in_progress`, `canceled` or `unknown` (the forges' `success`, `running`, `cancelled` … too); `unknown` when absent |
| `at` | RFC 3339 time |
| `images` | image references, where there are any |
| `sequence` | the order, where `id` is not a number |
| `cause` | why it was made |

The rollout's key is `deploy/generic/<environment>/<workload>/<id>`, so two
jobs that reuse a build number are still two rollouts. The body may be one
object, an array, or one object per line. A field the reader does not know,
or a status it cannot place, is refused with the record's position, so a
typo fails the step that wrote it. `environment`, `project` and `workload`
are not given in the query string: the record names its own.

In a Jenkinsfile, after the deploy:

```groovy
stage('Report rollout') {
  steps {
    withCredentials([string(credentialsId: 'drsg-token', variable: 'DRSG_TOKEN')]) {
      sh '''
        printf '{"id": %s, "workload": "vm/billing", "environment": "prod", "commit": "%s", "status": "succeeded"}' \
            "$BUILD_NUMBER" "$GIT_COMMIT" |
          curl -fsS --data-binary @- -H "Authorization: Bearer $DRSG_TOKEN" \
            "$DRSG_URL/ops/deploys?plane=shop&format=generic&apply=true"
      '''
    }
  }
}
```
