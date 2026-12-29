# ai-sandbox

A Rust CLI that runs the [pi-mage](https://github.com/deB4SH/pi-mage) pi-agent sandbox
from any project directory using **podman** or **docker**.

On every run `ai-sandbox` detects the container CLI on your system and logs what it
found to the console. It then starts an **ephemeral** sandbox container — your project
is mounted at `/workspace` and the container is removed as soon as the session ends —
and connects to it, so you land straight in the [pi coding agent](https://github.com/earendil-works/pi)
TUI. By default it resolves a prepared sandbox image from a Git repository of
scaffold flavors; the repository is cached on the host and no project Dockerfile
is generated automatically.

## Requirements

- [podman](https://podman.io) or [docker](https://docker.com) CLI on PATH.
- [Git](https://git-scm.com) CLI on PATH for Git-backed scaffolds (the default).
- A real terminal for interactive flavor selection and the sandbox TUI. Use
  `--flavor NAME` for non-interactive invocations.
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
ai-sandbox up            # choose a scaffold flavor, ensure image, attach to pi
ai-sandbox --flavor generic up  # non-interactive flavor selection
```

Commands:

```text
ai-sandbox up [--build]        # ensure image, start an ephemeral container attached to pi
ai-sandbox build [--no-cache]  # (re)build the sandbox image
ai-sandbox shell               # ephemeral container with a bash shell instead of pi
ai-sandbox run -- <cmd>...     # one-shot <cmd> in an ephemeral container
ai-sandbox --list-flavors      # list configured registry flavors, without a container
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
DIR`, `--image REF`, `--scaffold-repo URL`, `--flavor NAME`, `--list-flavors`
(see below), `--secrets-file PATH` (see below), and `--enable-pi-host-mount NAMES` (see
[Host pi config](#host-pi-config)).

## Choosing the sandbox image

The default image source is the
[ai-sandbox-scaffolds](https://git.macslabs.de/Public/ai-sandbox-scaffolds)
Git repository. Its `index.yaml` lists flavors and their content SHAs; each
flavor is a subdirectory containing at least a `Dockerfile` and any additional
files needed as its build context.

Set a project default in `.ai-sandbox/config.toml`:

```toml
[scaffold]
repository = "https://git.macslabs.de/Public/ai-sandbox-scaffolds"
```

Or override it for one invocation. Relative repository paths are resolved from
the project directory:

```bash
ai-sandbox --scaffold-repo /path/to/scaffolds --flavor generic up
```

To inspect the registry without selecting an image or starting a container,
use `ai-sandbox --list-flavors`. It prints one flavor name per line from the
currently fetched `index.yaml`, honors the same repository override and
configuration, and does not fast-forward the cache. It conflicts with
`--image` and `--flavor`.

Repository precedence is `--scaffold-repo` > `[scaffold].repository` > the
built-in repository above. `--flavor NAME` skips the flavor menu. Without it,
`up`, `shell`, `run`, and `build` show a numbered menu before starting a
container; non-interactive invocations must supply `--flavor`.

The complete image-source precedence is:

1. Explicit `--image REF`.
2. `AI_SANDBOX_IMAGE`, unless an explicit scaffold-selection flag is present.
3. Explicit `--scaffold-repo` or `--flavor`, which forces Git-backed mode.
4. A modified `.ai-sandbox/Dockerfile`, used as the legacy local build fallback.
5. The configured or built-in Git scaffold repository.

`--image` and the two scaffold-selection flags conflict. With an external image
reference, `up` pulls it when it is not present locally instead of building. An
existing local Dockerfile can still be explicitly built with `build` or
`up --build`; without one, use `up` without `--build` to pull the image.

### Flavor cache and updates

Repositories are cloned into
`${XDG_CACHE_HOME:-$HOME/.cache}/ai-sandbox/scaffolds/`, with a hash of the
repository location providing a collision-safe cache key. Later invocations
fetch the remote default branch without changing the checkout and compare the
cached and fetched `index.yaml` SHAs.

If the selected flavor changed, ai-sandbox asks before fast-forwarding the
cache. Accepting uses the new content; declining keeps the cached flavor when
it is available. Non-interactive mode never fast-forwards automatically: it
uses an available cached flavor or asks you to rerun interactively. Git-built
image tags include the project, flavor, and flavor SHA so updated content does
not reuse a stale image. The selected flavor directory is the Docker build
context.

### Legacy Dockerfile migration

ai-sandbox never overwrites or deletes an existing `.ai-sandbox/Dockerfile`.
A modified file remains a local fallback. A file exactly matching the old
embedded `assets/pi-mage.Dockerfile` is recognized as legacy generated output,
not as a customization, and is migrated to Git-backed selection. The embedded
copy is retained only as that signature; it is no longer written on first use.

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
  malformed line fails fast (with the line number) before image resolution.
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

Git flavors are cached outside the project and are never overwritten in your
project. To use a custom local image instead, edit or create
`.ai-sandbox/Dockerfile`; a modified file is kept and used as the fallback
unless an explicit image or scaffold-selection flag takes precedence. There is
no automatic regeneration step. Older versions also generated a `compose.yaml`;
it is no longer used — if you find one, it is safe to delete (the CLI prints a
note).

## Troubleshooting

**`no container engine found on PATH; install podman or docker`**

Neither CLI is on PATH. Install one of them, or pin the other with `--engine`.

**`the input device is not a TTY` / the pi TUI never appears**

The sandbox attaches to your terminal (`run -it`). Run `ai-sandbox` from an
interactive terminal, not from a script or a pipe.

**Bind mounts come back root- or nobody-owned**

See [Container user and rootless podman](#container-user-and-rootless-podman).

## Attribution

The legacy sandbox `Dockerfile` is vendored from
[deB4SH/pi-mage](https://github.com/deB4SH/pi-mage) (fetched 2026-12-06) and
retained in this binary to recognize old generated files. Current default
scaffolds come from the Git repository above. The upstream repository does not
include a LICENSE file.