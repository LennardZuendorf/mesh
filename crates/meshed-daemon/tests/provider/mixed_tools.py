#!/usr/bin/python3
"""Offline process substitutes. Only local Git and disposable stores are used."""
import base64
import datetime
import json
import os
from pathlib import Path
import subprocess
import sys

tool = Path(__file__).name
root = Path(__file__).parent
args = sys.argv[1:]
assert not {"SSH_AUTH_SOCK", "GH_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN", "GH_HOST"} & os.environ.keys()


def respond(data, code=200):
    print(f"HTTP/2 {code} Response\r\n\r\n" + json.dumps(data))
    sys.exit(int(code >= 400))


def host(i):
    assert i in range(4)
    return "github.com" if i < 2 else "team-one.ghe.com"


def revoked(i):
    return (root / f"d{i}.revoked").exists()


def api(i, path):
    owner = {"id": 100+i, "login": f"owner{i}", "type": "User"}
    if path == "/user":
        respond(owner)
    repo = f"owner{i}/d{i}"
    if path == f"/repos/{repo}/collaborators?per_page=100":
        respond([])
    assert path == f"/repos/{repo}"
    user = "git" if i < 2 else "team-one"
    respond(dict(id=200+i, name=f"d{i}", owner=owner, private=True, visibility="private",
                 clone_url=f"https://{host(i)}/{repo}.git", ssh_url=f"{user}@{host(i)}:{repo}.git"))


if tool == "openssl":
    fixture = sys.stdin.read()
    assert fixture.startswith("fixture-app.pem-")
    # Encode only synthetic profile and generation in the mock signature.
    sys.stdout.write(fixture.ljust(256, "."))
    sys.exit(0)

if tool == "curl":
    token = sys.stdin.read().strip().split("Bearer ")[1]
    if token.startswith("metadata-"):
        i = int(token.split("-")[1])
        prefix = f"https://api.{host(i)}"
        assert args[-1].startswith(prefix + "/")
        api(i, args[-1][len(prefix):])
    data = base64.urlsafe_b64decode(token.split(".")[2]+"==").decode().rstrip(".")
    i, generation = map(int, data.split("-")[-2:])
    url = f"https://api.{host(i)}/app/installations/{100+i}"
    if revoked(i) and generation == 1 and i % 2 == 0:
        respond({}, 403)
    if args[-1] == url:
        respond(dict(id=100+i, app_id=10+i, app_slug=f"app{i}", target_id=100+i,
                     account=dict(id=100+i, login=f"owner{i}", type="User"), suspended_at=None,
                     permissions={"contents":"write"} if i % 2 == 0 else {"metadata":"read"}))
    assert args[-1] == url+"/access_tokens"
    payload = json.loads(args[args.index("--data-binary")+1])
    if "repository_ids" in payload:
        assert i % 2 == 0 and payload == {"permissions":{"contents":"write"}, "repository_ids":[200+i]}
        token = f"fixture-d{i}"
    else:
        assert payload == {"permissions":{"metadata":"read"}}
        token = f"metadata-{i}"
    expiry = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(minutes=30)
    respond(dict(token=token, expires_at=expiry.isoformat(), repositories=[{"id":200+i}],
                 permissions=payload["permissions"]), 201)

assert Path.cwd().name == "transfer.git"
if tool == "ssh":
    assert "IdentityAgent=none" in args and "IdentitiesOnly=yes" in args
    key = Path(args[args.index("-i")+1]).read_text()
    i, generation = map(int, key.split("-")[-2:])
    hosts = next(arg.split("=",1)[1] for arg in args if arg.startswith("UserKnownHostsFile="))
    assert Path(hosts).read_text() == f"fixture-known_hosts-{i}-{generation}"
    assert i % 2 == 1 and args[-2] == ("git@github.com" if i<2 else "team-one@team-one.ghe.com")
    command, path = args[-1].split()
    assert path.strip("'") == f"owner{i}/d{i}.git"
    if revoked(i) and generation == 1:
        print("Permission denied (publickey).", file=sys.stderr)
        sys.exit(1)
elif tool == "mesh-identity":
    assert args == ["get"]
    profile, location = json.loads(os.environ["MESH_GIT_SCOPE"])
    i = int(profile["profile_id"][1:])
    fields = dict(line.strip().split("=",1) for line in sys.stdin if line.strip())
    assert fields["host"] == host(i) and fields["path"] == f"owner{i}/d{i}.git"
    assert location["url"] == f'https://{host(i)}/{fields["path"]}'
    if "MESH_REPO_ID" in os.environ:
        assert int(os.environ["MESH_REPO_ID"]) == 200+i
        assert json.loads(os.environ["MESH_REVIEW"])["private"]
    generation = profile["transport"]["isolated"]["grant"]["generation"]
    assert generation > 1 or not revoked(i)
    print(f"username=fixture\npassword=fixture-d{i}\n")
    sys.exit(0)
else:
    assert tool == "git-remote-https"
    i = int(args[-1].split("/d")[-1].split(".")[0])
    assert i % 2 == 0 and args[-1] == f"https://{host(i)}/owner{i}/d{i}.git"
    reply = subprocess.check_output(["/usr/bin/git", "credential", "fill"],
                                    input=f"url={args[-1]}\n\n".encode())
    assert f"password=fixture-d{i}\n".encode() in reply
    assert sys.stdin.readline() == "capabilities\n"
    print("connect\n",flush=True)
    action, command = sys.stdin.readline().split()
    assert action == "connect"
    print(flush=True)

assert command in ("git-upload-pack", "git-receive-pack")
os.execv("/usr/bin/git", ["git", command[4:], str(root/f"d{i}.git")])
