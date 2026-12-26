# Organization grants

An organization grant sets an access ceiling for one account, organization and client (`ifg`). It has a stable grant ID, a version, explicit repository IDs, one permission ceiling, an absolute expiration and an approval reference. Grant requests record a proposed replacement and its review deadline.

| State | Effective grant | Session behavior |
| --- | --- | --- |
| First request pending, denied or past the review deadline | None | Session exchange fails |
| Replacement request pending, denied or past the review deadline | The previously approved version, if still active | Sessions for that version continue within its bounds |
| Approved | The approved version and its explicit bounds | The previous version becomes unusable |
| Narrowed | A new version with a strict subset | The previous version becomes unusable |
| Revoked, expired, or original membership removed | None | Existing sessions and new exchanges for that version fail |

A request with `--permission write` includes read. `--permission none` and `--no-repositories` explicitly select empty access. Each request and narrowing supplies the complete bounds. A repository must be selected by its stable numeric ID. A currently invisible repository cannot be selected or disclosed in diagnostics. Access to an approved repository is still subject to current membership, role, Agent owner limits, the source PAT's scope and repository limits, and existing branch restrictions.

| Credential | Grant behavior |
| --- | --- |
| Existing PAT or device-login PAT | Existing behavior for normal commands. May request and exchange organization grants within its own scope |
| Browser login session for a person | User consent for self or a currently owned Agent. Organization administrators can inspect and revoke grants |
| Short-lived grant session | Explicit REST operations for one grant version. No anonymous fallback on those REST calls |
| SSH, Git Smart HTTP, CI job or runner token, OCI and other credential surfaces | Use their own credential model. Organization grant sessions do not authenticate those requests |

## Request and inspect

The examples use repository IDs 101 and 102. Replace the expiration with a future RFC 3339 timestamp. The CLI prints the same-instance approval URL as part of the pending request.

```sh
ifg --no-input auth grant request acme --permission write \
  --repo-id 101 --repo-id 102 --expires-at 2027-01-10T00:00:00Z
ifg auth grant list acme --jsonl
ifg auth grant view acme 42 --fields grant.state,grant.effective
ifg auth grant view acme "$REQUEST_UUID" --request --json
ifg auth status --org acme
```

If you lose the link, set `REQUEST_UUID` to the request ID and use the read-only `view --request` command above. A pending request on HTTPS or loopback includes `approval_url`.

Open the approval URL in a browser signed in as the account holder or the Agent's human owner. Review the organization, client, repository changes, permissions and expiration. Select **Approve** or **Deny**. The terminal command only creates the request. If the submission response was lost, inspect the grant's request history or repeat an identical submission with the same `--request-id UUID` supplied on the first attempt.

## Use and revoke

Pass the exact organization, grant ID and approved version to the one REST invocation. The client exchanges it for a session in memory. If the version is invalid or the server lacks protocol support, the REST operation fails before the client sends it.

```sh
ifg api orgs/acme/grants/repositories --org-grant acme/42/1
ifg api repos/acme/core/issues --org-grant acme/42/1
ifg api repos/acme/core/issues --org-grant acme/42/1 -X POST -f title='Follow up'
ifg auth grant narrow acme 42 --version 1 --permission read \
  --repo-id 101 --expires-at 2027-01-09T00:00:00Z
ifg --no-input auth grant revoke acme 42 --version 2 --yes
```

An invalid selector, missing bounds or an unconfirmed non-interactive revocation exits with code 2. An authentication or permission failure exits with code 4. A missing or hidden organization, grant or repository exits with code 8. A stale version or unsupported protocol exits with a nonzero status before the requested business operation.

For a version conflict, inspect the grant again before choosing another version. A request may have already completed after a connection failure. Reload the consent page to recover its state. After revocation, a new request and explicit consent are required. The existing `auth refresh` flow updates the login credential only.

## Integration verification

Use an isolated IronForge instance with matching build metadata and a temporary configuration directory. Run the grant scenario with the current CLI binary and the full server SHA.

```sh
CARGO_BIN_EXE_ifg=/absolute/path/to/ifg \
IFG_E2E_URL=http://127.0.0.1:PORT \
IFG_E2E_BUILD_COMMIT=FULL_SERVER_COMMIT \
IFG_E2E_GRANT_EXPIRES_AT=FUTURE_RFC3339 \
IFG_E2E_GRANT_NARROW_EXPIRES_AT=EARLIER_FUTURE_RFC3339 \
cargo test --locked -p ifg-e2e --test p2_org_grants -- --ignored --nocapture --test-threads=1
```
