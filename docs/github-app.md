# Set up a GitHub App for folder sync

Start with one empty private GitHub.com repository and a new folder containing
one test file. The App identifies the bot that delivers changes. Anyone with
read access to the repository can read the files and retained history.

To try Mesh without a GitHub account, use the [local folder example](../README.md#data-mesh)
or the [repository sync example](../README.md#repository-sync).

The [development wizard](operators/install.md) supports App delivery over HTTPS and a separate App API grant with [dedicated SSH transport](operators/ssh-handover.md). Use a new generation when changing either identity. Never paste the App key into a wizard prompt or an agent conversation.

## Prepare Mesh

[Install Mesh](../README.md#install) and keep the four binaries from the same
archive together. The v0.3.1 release used fixtures for GitHub App tests.
Verify delivery and restore with the trial repository before using real files.
Follow [Start a local daemon](operators/folder-backup.md#start-a-local-daemon) in a
disposable account. Keep the writer running. In your client terminal set
`RUNTIME` to the printed runtime path and `WRITER_STATE` to the exact
directory passed to `--writer-state`. Keep both paths across restarts.
On macOS, use the signed isolation package. The sandboxed transfer worker runs bundled Git and curl. If the worker is missing or fails verification, App access stops. Linux uses `/usr/bin/git` and `/usr/bin/curl`. Both platforms use `/usr/bin/openssl` for local App signing.

## Register and install the App

1. Create a private repository such as `mesh-trial`. Leave it empty.
   Check its collaborators, teams and organization access policy.
2. In the owner's GitHub settings, open **Developer settings → GitHub Apps →
   New GitHub App**. Give the bot a unique name and a homepage URL. Leave
   the callback and setup URLs blank and turn off **Active** under Webhook.
3. Give **Contents** read and write access and **Metadata** read access.
   For an organization, also grant **Members** read access so Mesh can check
   organization access. Limit installation to the account that owns the App.
4. Create the App and record its numeric **App ID**. The client ID serves
   a different purpose. Open **Install App**, choose the repository owner,
   select **Only select repositories**, select the trial repository and install.
5. Open the installed App's **Configure** page. Record the numeric installation
   ID at the end of the installation URL. Return to the App's **General**
   settings and generate a private key. Keep the downloaded PEM outside
   synced folders and source control.

GitHub documents [App registration](https://docs.github.com/en/apps/creating-github-apps/registering-a-github-app/registering-a-github-app),
[installation](https://docs.github.com/en/apps/using-github-apps/installing-your-own-github-app)
and [private key management](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/managing-private-keys-for-github-apps).

## Connect the installation

Use the new profile name `home` and generation `1`. Set `PEM` to the
downloaded file's absolute path, `OWNER` to the GitHub login or organization,
`REPO` to the short repository name, and `APP_ID` and `INSTALLATION_ID`
to the two numbers above. Run these commands as the writer's OS user.
Stop if the generation directory already exists.

```sh
umask 077
identity="${WRITER_STATE:?}/identities/home/1"
mkdir -p "$WRITER_STATE/identities/home" &&
  mkdir "$identity" &&
  install -m 0600 "${PEM:?}" "$identity/app.pem"
```

Check that the writer state and each directory through `1` are owner-only
(`0700`). Mesh uses the lowercase SHA-256 digest of the exact PEM file
as the signer ID. Only the digest goes on the command line.

```sh
SIGNER_ID=$(shasum -a 256 "$identity/app.pem" | awk '{print $1}')
mesh destination setup home --method app --owner "${OWNER:?}" \
  --app-id "${APP_ID:?}" --installation-id "${INSTALLATION_ID:?}" \
  --signer-id "$SIGNER_ID" --generation 1 --runtime "${RUNTIME:?}" \
  --save-grant "$identity/grant.json"
```

Check the owner, installation and permissions in the preview. Set `ID` and
`REV` to its preview ID and revision. The saved grant contains references.
Keep a private recovery copy separately from the signer.

```sh
mesh destination apply --preview "${ID:?}" --revision "${REV:?}" \
  --key connect-home-1 --runtime "$RUNTIME"
mesh destination list --runtime "$RUNTIME"
```

## Verify the first sync

Set `FOLDER` to the absolute path of the trial folder. After checking who
can access the repository, preview the exact destination.

```sh
mesh sync preview "${FOLDER:?}" --primary "home=https://github.com/$OWNER/${REPO:?}.git" \
  --reviewed-access --runtime "$RUNTIME"
```

Replace `ID` and `REV` with the **folder** preview values. Read every page
of [sync details](operators/cli.md#check-the-source-and-enable-sync). Check the paths,
readers and branch. Enabling sync allows incoming changes to modify the folder.

```sh
mesh sync details --preview "$ID" --runtime "$RUNTIME"
```

If the preview matches what you intend to share, enable the trial folder.

```sh
mesh sync enable --preview "$ID" --revision "$REV" --access \
  --key enable-home-trial-1 --runtime "$RUNTIME"
mesh sync list --runtime "$RUNTIME"
mesh status show --runtime "$RUNTIME"
```

Wait for a verified destination version. Compare it with the GitHub `main`
tip and inspect the test file. [Restore to a new directory](../README.md#restore)
and compare the bytes. Save a [recovery record](operators/folder-backup.md#prepare-for-device-loss).

If setup fails, check the exact owner spelling, installation selection, key
permissions and digest. For a replacement key, use a fresh generation
directory and a higher `--generation`, then review the new preview. Use
a new grant path and a new retry key for each distinct change. Replacing a
grant requires explicit access approval. Review all affected destinations
and readers, then set `ID` and `REV` to the replacement preview values and
`ROTATION_KEY` to a new retry key.

```sh
mesh destination apply --preview "${ID:?}" --revision "${REV:?}" --access \
  --key "${ROTATION_KEY:?}" --runtime "$RUNTIME"
```

**Optional repository creation** requires an organization installation on
all repositories with **Administration** read and write access. Only choose
this broader scope if you want Mesh to create private repositories. Pass
`--create` during destination setup and `--primary home` during folder preview.
Personal App installations use an existing repository.
