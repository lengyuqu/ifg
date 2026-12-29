# Dispatch a batch to IronForge

A local collaboration batch can run its Git workflow on its own. Platform dispatch is an explicit step for items whose repositories are already bound to IronForge by repository identity and numeric repository ID. A GitHub or plain Git item stays local.

Choose an IronForge instance explicitly with `IRONFORGE_URL`. Sign in with an account that can read its own profile and write collaboration data in the anchor and target repositories. Start a session in each mapped repository using `ifg -R OWNER/REPO collab --session-file FILE session start --name dispatch --client ifg`. Use the same account and instance for those sessions and for dispatch. Supply the existing private files separately using `--session`. Each file is bound to its repository and instance.

## Mapping

Supply a coordinator-approved JSON file with `--mapping`. An example with two items in different repositories follows. The P0 manifest already associates each item with its own repository. The rules ref is optional and can be an immutable commit ID.

```json
{
  "schema": "ifg.collab.dispatch-mapping/1",
  "binding": "required",
  "anchor_repo_id": 17,
  "group_title": "December maintenance",
  "items": [
    {
      "item": "A1",
      "template_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
      "version": 1,
      "params": {"area": "server"},
      "rules_ref": "refs/heads/main"
    },
    {
      "item": "B1",
      "template_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
      "version": 3,
      "params": {"area": "client"}
    }
  ]
}
```

The array fixes link order. Item IDs must be active and unique. Template IDs and explicit positive versions are repository-scoped. Parameter names must match the title pattern. The task uses the item's declared branch and paths, and the creating session owns it. The plan records the selected rules commit and a digest of the discovery result when a rules ref is supplied. IronForge does not infer whether anyone read those rules.

The anchor name comes from `--anchor` and its numeric ID comes from `anchor_repo_id`. If the manifest declares an anchor, both must match that repository. For a required binding, the anchor also needs a manifest repository entry, and every active required IronForge item needs a template mapping. For an optional binding, the explicit item list may cover a subset, and local delivery can continue independently. A batch with an existing platform group or task ID can only reuse the exact IDs established in its dispatch journal. To preview a local-only batch, omit `--mapping` and any session arguments. It reports `unbound` without an HTTP request.

Use an anchor title suitable for all collaboration readers of the anchor. Group readers may have different access to linked repositories.

## Preview, apply, and publish

```sh
export IRONFORGE_URL=https://forge.example.org
ifg collab batch dispatch --batch ./round --anchor team/server \
  --mapping ./approved-dispatch.json \
  --session team/server=./server.session --session team/client=./client.session
```

Preview only reads input files and platform facts. Check the template versions and rules commits, then copy the returned `plan_digest` and repeat the command with `--apply PLAN_DIGEST`. Add `--summary` for a compact display. Without it, the command prints a single JSON report. The digest covers the manifest revision and exact bytes, instance, account, sessions, mapped object identities, ordered actions, parameters, template snapshots, and resolved rules. Publishing a newer template version leaves the pinned version available. Before the first write, a changed mapping or moving rule ref requires a fresh preview. Once execution begins, replay uses the pinned rules commit.

Apply first establishes the coordination group, then creates template tasks, and finally appends task links in the mapped order. It rechecks repository identity, caller access, and collaboration capability at each step. Session liveness is checked through the repository's read-only session list. The mutation itself verifies the session secret and its account ownership. Each append checks the anchor's current group version and the visible links against the previous receipts. A missing, removed, hidden or concurrently changed link blocks further appends.

Apply leaves the P0 manifest untouched. For a required binding, keep the platform prerequisite pending until all actions are verified and the task IDs are published. Repeat the command with `--publish PLAN_DIGEST` in place of `--apply` to read back all remote objects and atomically publish the next manifest revision with its anchor, group and task IDs. An optional mapping can be published when it has a manifest anchor. Repeating a completed publication uses the same revision and IDs.

## Interrupted dispatch

Keep the batch directory, including `p1/dispatch/journal.json`. Before sending a mutation, ifg saves the action, acting account/session, stable request key and payload digest. It saves acknowledged object IDs before verification. The short-lived batch lock protects atomic writes, and a separate dispatch lock keeps overlapping executors from submitting the same intent. The journal contains no credentials or session file paths.

- Repeat the same approved apply with the original account and sessions. An acknowledged object is checked by ID. An action whose acknowledgement was lost can be retried with the identical key and payload while its original session and capability remain available. A compatible, unrelated manifest revision can receive a new preview while retaining the original request keys.
- Use `--reconcile OP_ID` to inspect an action's receipt without writing. An interrupted action whose result cannot be proved is reported as `unknown` with `REMOTE_RESULT_UNKNOWN`. The response or readback failure, when available, is identified separately.
- To record a proven object after a session ends or changes, use `--reconcile OP_ID --bind OBJECT_ID`. Obtain the object ID from independent evidence of the original request. The command verifies the original creator, repository and object contents, including the task template snapshot or the group's link position. It never posts a replacement during reconciliation. A title match alone is insufficient.
- If permissions are revoked, a request key conflicts, or an old server lacks the required capability, affected actions stop. Keep unknown receipts for manual investigation. An optional platform binding can remain pending while the local Git workflow proceeds.

`remote_requests` counts mutation requests in the current invocation. An acknowledged or manually bound ID is reported only after a successful authorized readback. Template text and rules remain user content. The invocation uses the selected IronForge instance for platform calls. Git refs and project files are outside the dispatch operation.
