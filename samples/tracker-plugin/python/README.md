# Python Tracker plugin sample

This sample is a small FlakeRadar Tracker plugin. It uses only the Python
standard library and keeps issues, comments and idempotency records in memory.
Use it to try the plugin contract and `flakeradar tracker check`.

Start it with a token. The token is the Bearer token that FlakeRadar sends to
the plugin; the Jira or Linear credential, when a real plugin connects to one of
those systems, stays inside the plugin.

```bash
PLUGIN_TOKEN='a-secret-token' python3 plugin.py --port 8081
```

Run the contract check in another terminal. It creates real issues in the named
Destination and leaves them there.

```bash
flakeradar tracker check http://127.0.0.1:8081 --destination QA
```

Enter `a-secret-token` at the prompt, or pipe it on standard input:

```bash
printf '%s\n' 'a-secret-token' | \
  flakeradar tracker check http://127.0.0.1:8081 --destination QA
```

Run the unit tests with:

```bash
python3 -m unittest discover -s samples/tracker-plugin/python -v
```

The sample accepts any Destination string. It reports `max_state_batch` 100 and
`max_body_chars` 60000. A restart clears all issues and keys, so it is not a
durable issue store; a production plugin keeps keys while its issues exist and
for at least 24 hours after the first accepted answer.
