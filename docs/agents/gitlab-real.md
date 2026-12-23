# Real GitLab check

The optional GitLab adapter test in `crates/flakeradar/tests/trackers/gitlab_real.rs`
runs only when `FLAKERADAR_TEST_GITLAB_URL` and `FLAKERADAR_TEST_GITLAB_TOKEN`
(root personal access token with the `api` scope) are set. It is not a CI job.

Start one pinned container on a free 127.0.0.1 port (the example uses 8929),
with data inside the container and the low-memory omnibus settings:

```bash
CFG="external_url 'http://127.0.0.1:8929'
puma['worker_processes'] = 0
sidekiq['concurrency'] = 5
prometheus_monitoring['enable'] = false
alertmanager['enable'] = false
gitlab_exporter['enable'] = false
gitlab_kas['enable'] = false
node_exporter['enable'] = false
postgres_exporter['enable'] = false
prometheus['enable'] = false
puma['exporter_enabled'] = false
redis_exporter['enable'] = false
sidekiq['metrics_enabled'] = false
registry['enable'] = false
gitlab_pages['enable'] = false
gitlab_rails['env'] = { 'MALLOC_CONF' => 'dirty_decay_ms:1000,muzzy_decay_ms:1000' }
gitaly['configuration'] = { concurrency: [{ 'rpc' => '/gitaly.SmartHTTPService/PostReceivePack', 'max_per_repo' => 3 }, { 'rpc' => '/gitaly.SSHService/SSHUploadPack', 'max_per_repo' => 3 }] }
gitaly['env'] = { 'MALLOC_CONF' => 'dirty_decay_ms:1000,muzzy_decay_ms:1000', 'GITALY_COMMAND_SPAWN_MAX_PARALLEL' => '2' }
gitlab_rails['initial_root_password'] = 'X7!vQ2#nM9\$pL4@zR8&kT3%'
gitlab_rails['usage_ping_enabled'] = false
"
docker run -d --name fr435-gitlab --rm --memory 5g --cpus 3 \
  --shm-size 256m -p 127.0.0.1:8929:8929 --hostname 127.0.0.1 \
  -e GITLAB_OMNIBUS_CONFIG="$CFG" \
  gitlab/gitlab-ce:19.7.0-ce.0@sha256:ee679d1bf127f7494bf39b8028193b4fab2dc71705856c19fc6f78ef94fc3716
```

Wait until `http://127.0.0.1:8929/users/sign_in` answers 200 (about 6 minutes;
`/-/readiness` is not mounted in GitLab 19). Then create a root token:

```bash
docker exec fr435-gitlab gitlab-rails runner '
u = User.find_by_username("root")
t = u.personal_access_tokens.create!(name: "fr435-admin", scopes: [:api], expires_at: Date.today + 30)
puts t.token
'
```

Run the curl checks and the test:

```bash
GITLAB_URL=http://127.0.0.1:8929 \
GITLAB_ADMIN_TOKEN=glpat-... scripts/gitlab-real-check.sh
FLAKERADAR_TEST_GITLAB_URL=http://127.0.0.1:8929 \
FLAKERADAR_TEST_GITLAB_TOKEN=glpat-... \
  cargo nextest run --all-features -E 'binary(trackers) & test(a_real_gitlab)'
```

Stop and remove the container when done:

```bash
docker stop fr435-gitlab
```
