# ai-sandbox

A Rust CLI that runs the [pi-mage](https://github.com/deB4SH/pi-mage) pi-agent sandbox
from any project directory using **podman** or **docker**.

On every run `ai-sandbox` detects the container CLI on your system and logs what it
found to the console. It then starts an **ephemeral** sandbox container — your project
is mounted at `/workspace` and the container is removed as soon as the session ends —
and connects to it, so you land straight in the [pi coding agent](https://github.com/earendil-works/pi)
TUI. On first use it scaffolds `.ai-sandbox/Dockerfile` (the pi-mage Dockerfile,
vendored and embedded in the binary) for building the sandbox image locally.

## Requirements

- [podman](https://podman.io) or [docker](https://docker.com) CLI on PATH.
- A real terminal (the sandbox attaches to your TTY so the pi TUI works).
- Rust toolchain (only to build from source).

No compose backend, no Docker-API socket, no daemon management: `ai-sandbox` drives
the detected CLI's own `run`, `build`, and `pull` commands directly.

## Engine detection

Before anything else, `ai-sandbox` looks for `podman` then `docker` on PATH (pin
either with `--engine`) and logs the result:

```text
ai-sandbox: engine: podman (/usr/bin/podman) — podman version 5.99.0
```

If neither CLI is found it stops with an error before touching your project.

## Quickstart

```bash
cargo install --path .   # or: cargo build --release

cd my-project
ai-sandbox up            # ensure image, start an ephemeral container, attach to the pi TUI
```

Commands:

```text
ai-sandbox up [--build]        # ensure image, start an ephemeral container attached to pi
ai-sandbox build [--no-cache]  # (re)build the sandbox image
ai-sandbox shell               # ephemeral container with a bash shell instead of pi
ai-sandbox run -- <cmd>...     # one-shot <cmd> in an ephemeral container
ai-sandbox completion <shell>  # bash | zsh | fish | elvish | powershell
```

A bare `ai-sandbox` is an alias for `up`.

### Ephemeral by design

Every `up`/`shell`/`run` starts a fresh container with `--rm`: it is created, you are
attached to it, and it is removed when the session ends. There is no stack to start,
stop, or clean up — the next `up` is a completely fresh slate. What survives between
sessions is your project directory (the only thing mounted); pi extensions and config
come from the image itself, so nothing in the container shadows them.

`run` replaces the image's `pi` entrypoint, so `ai-sandbox run -- ls` runs `ls`, not
`pi ls`.

Global flags: `--engine auto|podman|docker` (default `auto`: podman first, then
docker), `--dry-run` (print resolved commands instead of executing), `--project-dir
DIR`, `--image REF` (see below), `--secrets-file PATH` (see below), `--enable-pi-host-mount
NAMES` (see [Host pi config](#host-pi-config)).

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
- Values are handed to the container engine through the child process environment
  and passed as name-only `-e NAME` flags; they never appear in the engine's argv
  and are never written to disk. `--dry-run` lists names only.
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
| `~/.pi/agent/<name>` (opt-in) | `/home/worker/.pi/agent/<name>` | host pi sessions/extensions/themes (see below) |

That is the only mount, deliberately: the sandbox image ships pi extensions (e.g. the
litellm provider) and config in `/home/worker/.pi`, so mounting your host `~/.pi` root
there would **shadow** them — a bind mount replaces the directory, and the image's
config, npm-installed extensions, and auth would disappear. `ai-sandbox` therefore
never mounts the `.pi` root, but an opt-in flag can mount selected *subdirectories*
of `~/.pi/agent` — see [Host pi config](#host-pi-config).

Environment variables matching the allowlist below are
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

## Host pi config

By default the sandbox uses only the pi config baked into the image. If you keep
pi directories in your host `~/.pi/agent` (sessions, global extensions, themes),
you can bring selected ones into the sandbox — but only as **subdirectories of
`agent/`**, never the `.pi` root, so the image's bundled config (`settings.json`,
npm-installed extensions such as the litellm provider, `auth.json`) is never
shadowed:

```bash
ai-sandbox --enable-pi-host-mount "sessions,extensions,themes" up
```

Each name `N` mounts `~/.pi/agent/N` → `/home/worker/.pi/agent/N` — the paths
are built automatically, so just list the plain directory names.

Or persistently per project in `.ai-sandbox/config.toml`:

```toml
[pi]
host_mount = ["sessions", "extensions", "themes"]
```

Details:

- Off by default: with no flag and no `[pi] host_mount`, no pi host directories
  are mounted.
- A non-empty `--enable-pi-host-mount` list replaces the config list for that
  invocation.
- Missing `$HOME`, a missing `~/.pi`, or a missing individual name is skipped
  silently; the sandbox starts as usual.
- Names must be plain directory names (no `/`, no `..`) — anything else fails
  fast at config load (config) or is rejected by the flag parser.
- The `.pi` root is never mounted under any setting — do that yourself if you
  really want to replace the image's pi config wholesale.

Note: mounting `sessions` also shadows the (empty, ephemeral) sessions directory
in the image — that is usually the point: your pi session history then survives
between sandbox runs.

## Container user and rootless podman

The container must run as an identity that can write to your bind-mounted files.
`ai-sandbox` picks it automatically:

- **rootless podman** (the common dev setup): the container gets
  `--userns=keep-id:uid=1001,gid=1001` — your host user is mapped onto the image's
  `worker` uid/gid, so the container runs as the image intends (`USER worker`) and
  files created in bind mounts stay owned by you.
- **docker / rootful podman**: there is no user-namespace mapping, so the container
  runs directly as your host uid/gid (`--user`), keeping bind-mounted files
  user-owned.

A `SANDBOX_UID`/`SANDBOX_GID` pair you export (both must be set) always overrides the
automatic choice — the container then runs directly as that uid/gid under every
engine:

```bash
SANDBOX_UID=0 SANDBOX_GID=0 ai-sandbox up   # force container root
SANDBOX_UID=$(id -u) SANDBOX_GID=$(id -g) ai-sandbox up   # force host uid
```

If files created inside the sandbox come back root- or nobody-owned, adjust your
`/etc/subuid` / `/etc/subgid` ranges, or pin the uid/gid explicitly as above.

## The scaffold

The scaffold is never overwritten: edit `.ai-sandbox/Dockerfile` freely and
`ai-sandbox` will keep using your version. Delete `.ai-sandbox/` to regenerate
defaults. Older versions of `ai-sandbox` also generated a `compose.yaml`; it is no
longer used — if you find one, it is safe to delete (the CLI prints a note).

## Troubleshooting

**`no container engine found on PATH; install podman or docker`**

Neither CLI is on PATH. Install one of them, or pin the other with `--engine`.

**`the input device is not a TTY` / the pi TUI never appears**

The sandbox attaches to your terminal (`run -it`). Run `ai-sandbox` from an
interactive terminal, not from a script or a pipe.

**Bind mounts come back root- or nobody-owned**

See [Container user and rootless podman](#container-user-and-rootless-podman).

## Attribution

The sandbox `Dockerfile` is vendored from
[deB4SH/pi-mage](https://github.com/deB4SH/pi-mage) (fetched 2026-12-06) and embedded
in this binary; the copy written into your project carries the same provenance
header. The upstream repository does not include a LICENSE file.