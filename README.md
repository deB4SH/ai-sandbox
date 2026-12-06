# ai-sandbox

A Rust CLI that runs the [pi-mage](https://github.com/deB4SH/pi-mage) pi-agent sandbox from
any project directory using **podman** or **docker compose**.

On first use, `ai-sandbox` scaffolds a `.ai-sandbox/` directory in the current working
directory containing a `compose.yaml` and the pi-mage `Dockerfile` (vendored, embedded in
the binary). The sandbox runs the [pi coding agent](https://github.com/earendil-works/pi)
as a non-root `worker` user with the project mounted at `/workspace`.

## Requirements

- [podman](https://podman.io) or [docker](https://docker.com)
- A compose backend: the `compose` plugin (`docker compose` / `podman compose`), or the
  standalone `podman-compose` / `docker-compose`.
- Rust toolchain (only to build from source).

## Quickstart

```bash
cargo install --path .   # or: cargo build --release

cd my-project
ai-sandbox up            # builds/pulls the image, starts the stack, attaches to the pi TUI
```

Other commands:

```text
ai-sandbox up [--build]        # ensure image, start stack detached, attach to pi natively
ai-sandbox build [--no-cache]  # (re)build the sandbox image
ai-sandbox down [--purge]      # stop/remove the stack (--purge also removes volumes)
ai-sandbox shell               # start the stack if needed, shell in it via native exec
ai-sandbox exec -- <cmd>...    # run <cmd> in the running stack (non-TTY)
ai-sandbox run -- <cmd>...     # one-shot <cmd> in an ephemeral container
ai-sandbox logs [-f]           # sandbox logs
ai-sandbox completion <shell>  # bash | zsh | fish | elvish | powershell
```

`up` and `shell` deliberately avoid the compose backend's attach path: some
combinations (e.g. `podman compose` delegating to docker-compose over the
podman socket) do not stream a long-running container's TTY, leaving the
terminal empty until Ctrl+C. Instead they run `compose up -d`, wait for the
container (dumping logs if the entrypoint died), then attach with the engine's
own `attach`/`exec`, which streams the TTY reliably. Detach from an attached
session with Ctrl+P Ctrl+Q — the stack keeps running; `up` again re-attaches.

Global flags: `--engine auto|podman|docker` (default `auto`: podman first, then docker),
`--dry-run` (print resolved commands instead of executing), `--project-dir DIR`,
`--image REF` (see below), `--secrets-file PATH` (see below).
A bare `ai-sandbox` is an alias for `up`.

## Choosing the sandbox image

By default the image is built from the scaffolded Dockerfile and tagged
`localhost/ai-sandbox:<project>`. To run a prebuilt image — for example from your own
registry:

```bash
ai-sandbox --image rm.macslabs.de/containerimages/pi-mage:0.1.3 up
# or persistently for every invocation:
export AI_SANDBOX_IMAGE=rm.macslabs.de/containerimages/pi-mage:0.1.3
```

Precedence: `--image` > `AI_SANDBOX_IMAGE` > local default. With a custom image
reference, `up` pulls it when it is not present locally instead of building; `--build`
still builds from the local Dockerfile.

## Secrets file

Keep secrets out of your shell environment: store them in a dotenv-style file and
point `ai-sandbox` at it with `--secrets-file` (or the `AI_SANDBOX_SECRETS_FILE`
env var; the flag wins):

```bash
mkdir -p ~/.config/ai-sandbox
umask 077  # make the file owner-only
$EDITOR ~/.config/ai-sandbox/secrets.env
```

```text
# comments and blank lines are ignored; values may be quoted
ANTHROPIC_API_KEY=sk-ant-...
export GITHUB_TOKEN=ghp_...
LITELLM_API_KEY="sk-litellm-..."
```

```bash
ai-sandbox --secrets-file ~/.config/ai-sandbox/secrets.env up
```

Details:

- Entries from the file are forwarded into the container **regardless of the
  `[env] allow` list** — the file itself is the explicit grant. The allowlist
  still applies to variables taken from the host environment.
- On a name collision, the file's value wins over a same-named host environment
  variable (it is the more specific, user-chosen source).
- Values are passed to the compose backend through the container process
  environment; `ai-sandbox` never writes them to disk — the runtime override
  file it generates contains only `${KEY:-}` interpolations, and dry-run output
  lists names only.
- Relative paths resolve against the project directory. A missing file or a
  malformed line fails fast (with the line number) before anything is scaffolded.
- Keep the file `chmod 600` and out of version control; treat it like an SSH key.

## Shell completion

bash:

```bash
echo 'source <(ai-sandbox completion bash)' >> ~/.bashrc
```

zsh:

```bash
ai-sandbox completion zsh > "${fpath[1]}/_ai-sandbox"   # then restart the shell
# or, per-session:
eval "$(ai-sandbox completion zsh)"
```

## What gets mounted

| Host                | Container             | Purpose                          |
|---------------------|-----------------------|----------------------------------|
| project directory   | `/workspace`          | the code you are working on      |
| `~/.pi`             | `/home/worker/.pi`    | persistent pi config/extensions  |

`~/.pi` is created if missing. Environment variables matching the allowlist below are
forwarded into the sandbox:

- `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GITHUB_TOKEN`, `GH_TOKEN`
- everything with the `LITELLM_` prefix

Prefer storing secrets in a file instead of your shell environment? See
[Secrets file](#secrets-file).

Extend the allowlist in `.ai-sandbox/config.toml`:

```toml
# optional engine override (same values as --engine; the flag wins)
engine = "auto"

[env]
allow = ["FOO_*", "BAR_KEY"]   # trailing * = prefix rule
```

## Container user and rootless podman

The container must run as an identity that can write to your bind-mounted files.
`ai-sandbox` picks it automatically:

- **rootless podman** (the common dev setup): only container uid 0 is mapped to the
  host user, so the container runs as uid/gid `0` — namespaced root, not real root.
- **docker / rootful podman**: the container runs as your host uid/gid, injected as
  `SANDBOX_UID`/`SANDBOX_GID`, so files stay owned by you.

A `SANDBOX_UID`/`SANDBOX_GID` you export always overrides the automatic choice:

```bash
SANDBOX_UID=0 SANDBOX_GID=0 ai-sandbox up   # force container root
SANDBOX_UID=$(id -u) SANDBOX_GID=$(id -g) ai-sandbox up   # force host uid
```

If files created inside the sandbox come back root- or nobody-owned, adjust your
`/etc/subuid` / `/etc/subgid` ranges, or pin the uid/gid explicitly as above.

The scaffold is never overwritten: edit `.ai-sandbox/compose.yaml` freely and
`ai-sandbox` will keep using your version. Delete `.ai-sandbox/` to regenerate
defaults. (Scaffolds generated before the TERM-forwarding fix print a note;
delete `.ai-sandbox/` to pick up the fix — TUIs like pi need `TERM` inside the
container, which compose does not forward on its own.)

## Troubleshooting

**`Cannot connect to the Docker daemon at unix:///run/user/$UID/podman/podman.sock`**

Your `DOCKER_HOST` points at podman's Docker-compatible API socket, but the podman
socket service is not running. This is common when `podman compose` delegates to
`docker-compose` ("Executing external compose provider …"), which then needs that
endpoint. Fix:

```bash
systemctl --user enable --now podman.socket
```

`ai-sandbox` checks this up front and prints the same guidance (plus alternatives)
as soon as it resolves the engine, before running anything.

**The pi TUI never appears / console stays empty until Ctrl+C**

The compose backend's attach path isn't streaming the container's TTY (a known
weak spot when `podman compose` delegates to docker-compose over the podman
socket). Current `ai-sandbox` versions bypass this: `up`/`shell` start the stack
detached and attach through the engine natively. If you see this anyway, make
sure your scaffold forwards `TERM` (delete `.ai-sandbox/` to regenerate).

## Attribution

The sandbox `Dockerfile` is vendored from
[deB4SH/pi-mage](https://github.com/deB4SH/pi-mage) (fetched 2026-12-06) and embedded in
this binary; the copy written into your project carries the same provenance header. The
upstream repository does not include a LICENSE file.