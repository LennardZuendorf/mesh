# Dedicated SSH and private gh

SSH handover and private gh require the verified Mesh package. On macOS even an existing GitHub App grant requires the signed transfer worker for API access. Keep the previous installation intact until you have verified the new package. Point `--state` at the canonical private writer state directory configured for the daemon. Setup authenticates the compatible daemon before preparing a credential or checking Git access. Set `--runtime` to that daemon’s canonical runtime directory. The default is `runtime` beside `--state`. If a daemon is unavailable, use `mesh install` to review starting a temporary setup session. All commands below accept `--json` for previews and read-only inspection.

## Prepare a dedicated SSH key

Get the server public key and its SHA-256 fingerprint from a trusted source. For GitHub.com, use GitHub's published SSH host keys and fingerprints. For Enterprise Cloud, use the approved tenant's host keys. Confirm the fingerprint independently and use the exact SSH login and repository URL for the tenant.

Prepare the GitHub App separately. Put its signer in the private generation directory at `STATE/identities/PROFILE/GENERATION/app.pem` with file mode `0600`. Use the App's installation ID for `user_id`, the target owner's numeric ID for `owner_id`, and the GitHub App slug for `login` and the owning account or organization name for `owner`. Keep the App signer separate from the SSH key and local commit signing.

Save a public setup scope to `ssh-setup.json`. This example uses synthetic IDs and a fixture host key. Replace these values with the independently verified values for the target. The all-zero SSH file digests are placeholders. Mesh returns the actual digests after staging.

```json
{
  "profile": {
    "profile_id": "mirror",
    "revision": 0,
    "label": "mirror",
    "host": "github.com",
    "owner": "example-org",
    "account": {
      "github": {
        "user_id": 21,
        "owner_id": 22,
        "login": "mesh-example-app",
        "context": null
      }
    },
    "transport": {
      "isolated": {
        "grant": {
          "generation": 1,
          "git": {
            "ssh": {
              "key_id": "0000000000000000000000000000000000000000000000000000000000000000",
              "host_key": "0000000000000000000000000000000000000000000000000000000000000000"
            }
          },
          "api": {
            "app": {
              "app_id": 11,
              "installation_id": 21,
              "signer_id": "1111111111111111111111111111111111111111111111111111111111111111"
            }
          },
          "create": false
        }
      }
    },
    "byte_limit": 104857600
  },
  "location": {"url": "git@github.com:example-org/example.git"},
  "branch": "refs/heads/main",
  "repository_id": 41,
  "host_public_key": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB",
  "host_fingerprint": "SHA256:RXm/ruZ0eTzRXKwi1AQEDynB0VgHQ2ac9KPSFdf/YnA",
  "scope": "deploy_key"
}
```

```sh
mesh identity ssh prepare --state "$STATE" --runtime "$RUNTIME" --file ssh-setup.json
mesh identity ssh prepare --state "$STATE" --runtime "$RUNTIME" --file ssh-setup.json --confirm "$PREVIEW" --revision "$REVISION" --key "$KEY"
mesh identity ssh public --state "$STATE" --runtime "$RUNTIME" --file ssh-setup.json
```

Prepare and public show the public key fingerprint and both file SHA-256 digests. Pass the key file digest as `--key-id` and the known hosts file digest as `--host-key` in destination setup. With `--json`, save the preview's `data.setup` or the prepared identity's `data.identity.setup` directly as the next input file. IDs and revisions in these records are decimal strings.

Register the returned public key as a writable deploy key for the reviewed repository if policy permits. If policy denies deploy keys, an account key requires a new preview with `"scope": "account_key"`. An account key inherits the account's repository access.

To import an existing dedicated key from a human terminal, add its public fingerprint as `import_fingerprint` and obtain a fresh preview. Open the protected key from a trusted picker or local file descriptor and pass its descriptor number with `--import-fd` on confirmation. The file must be owned by you and have no group or other permissions. Importing preserves the original and cannot revoke other copies.

```sh
mesh identity ssh verify --state "$STATE" --runtime "$RUNTIME" --file ssh-setup.json --json
mesh identity ssh verify --state "$STATE" --runtime "$RUNTIME" --file ssh-verify.json --confirm "$PREVIEW" --revision "$REVISION" --key "$KEY"
```

Save the verification preview’s `data.setup` as `ssh-verify.json` and confirm its `data.preview` and `data.revision`. Choose a fresh retry key for each approval. Reuse the same key, preview and inputs after a lost reply. A completed result can replay after its preview expires.

Verification reads the exact branch through Git, checks the private repository ID through the separate App and records evidence for that branch. The folder sync wizard carries the verified ref to enrollment and rejects a different branch. A missing branch requires separately approved initialization. A successful read reports write access as unverified. A confirmed delivery and exact ref readback establish write access. Use `mesh destination setup --method ssh` with the returned key and host file digests to review the profile. Apply and enable sync only after reviewing the destination and delivery preview. To rotate a key, stage a higher generation and verify each required binding before confirming a replacement.

## Private GitHub CLI

Issue a credential for Mesh with the intended repository scope and sufficient metadata access. Keep it in a protected descriptor opened in a human terminal. The Mesh-owned Keychain entry uses the reviewed state identity, host, profile, account and generation. In `mesh install`, choose `gh`, review the public profile and select the protected token file when prompted. The installer uses its authenticated setup session for sign-in and destination review.

Use the same public profile structure as the SSH example. Set `account.github.user_id` and `account.github.login` to the intended GitHub user and `owner_id` to the intended owner. For private gh, the input file contains only the profile object shown under `profile` above. Replace its `transport` field with:

```json
{
  "isolated": {
    "grant": {
      "generation": 1,
      "git": "github_https",
      "api": {"private_gh": {"account_id": 33}},
      "create": false
    }
  }
}
```

```sh
mesh identity gh login --state "$STATE" --runtime "$RUNTIME" --file gh-profile.json
mesh identity gh login --state "$STATE" --runtime "$RUNTIME" --file gh-profile.json --confirm "$PREVIEW" --revision "$REVISION" --key "$KEY" --import-fd 3
mesh destination setup mirror --runtime "$RUNTIME" --method private-gh --host github.com --owner example-org --account-id 33
```

Use the same protected credential when retrying an approved login. The login command verifies the user and owner before adding the Keychain entry. Use the same profile ID, owner, host and generation during destination setup. A replacement credential requires a new generation and destination review. The JSON invocation pauses for a human when protected credential input is required.
