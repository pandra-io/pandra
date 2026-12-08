# Records as earlier Pandras wrote them

This directory is a data directory that holds one record of each kind, as a Pandra wrote it. `tests/it/earlier_records.rs` copies it into a test's data directory and reads each record through the public reader, so a field that a later Pandra makes required fails a test.

Never change or delete a file here. When a record kind gets a new form, add a file of the new form beside the old one and a test that reads it.

`@DATA@` in a file stands for the data directory's path, which the test writes in its place: a generated workspace's path names the data directory.

| File | Form |
|---|---|
| `store/names.json` | before 0.1.0: no `manifest_name` |
| `store/references/9fda84caa67bcbcebc2e5508b8c7f2c0f15abe64c4c94e1adae03ab48ec81494.json` | before 0.1.0: a `references` map instead of `installed` and `pins`, and package entries without `name` |
| `approvals/sources/9fda84caa67bcbcebc2e5508b8c7f2c0f15abe64c4c94e1adae03ab48ec81494.json` | before 0.1.0: no `hooks` or `hook_dirs` |
| `quests/01010101010141018101010101010101/events.jsonl` | before 0.1.0: a `session` line without `run_id` |
| `quests/01010101010141018101010101010101/quest.json` | as written before 0.1.0 |
| `sessions/01010101010141018101010101010101/session.json` | as written before 0.1.0 |
| `sessions/01010101010141018101010101010101/runs/07070707070747078707070707070707/events.jsonl` | as written before 0.1.0 |
| `run/07070707070747078707070707070707.json` | as written before 0.1.0 |
| `environments/homes/01010101010141018101010101010101/.pandra-home.json` | as written before 0.1.0 |
| `vm/images/refs/dd21b1d50090d9d5fe071dc9232496aa6edf7c0b223b1df949961dd2a9ba5551.json` | as written before 0.1.0 |
| `vm/images/62c66a7a5dd70c3146618063c344e531e6d4b59e379808443ce962b3abd63c5a-w1/image.json`, with its `disk.img` | as written before 0.1.0 |
| `vm/disks/0123456789abcdef0123456789abcdef/policy.json` | as written before 0.1.0 |

Pandra's own registry logins, `registry-credentials.json`, are frozen in `crates/pandra-oci/tests/records/`, as written before 0.1.0, and read by `crates/pandra-oci/tests/it/credentials.rs`.
