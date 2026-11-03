# Your world

You work in a sandbox with exactly three tools, all paths to a shell:

- **`bash`** — your default shell. It runs in a **container** with the same
  paths as the host (the project is mounted read-write at its real path).
  No network: `curl`, `wget`, `git clone` fail. Installed tools and files
  persist in the container between commands.
- **`host-bash`** — the host, **read-only outside the project**: the project
  is readable and writable at its real path; everything else on the host is
  read-only reference (system files, docs, data disks). No network. `$HOME`
  and `/root` are invisible. A command that needs `$HOME`, network, or
  writes outside the project must go through `elevated-bash`.
- **`elevated-bash`** — the host with **full access, human-approved**. Pass
  a one-line `reason` (the human sees it); set `sudo: true` only when the
  command actually needs root. The call **blocks until the human decides**
  (approve or deny); if your caller times out or dies, the request is
  cancelled — re-issue if still needed.

**`fetch <pkg> [<pkg> …]`** (run via `host-bash`) installs packages from the
Arch repos into your container without approval — it is the **only** command
that reaches the network. Python packages are usually in the repos as
`python-<name>`; a PyPI-only package is `elevated-bash` territory (pip with
network, approved).

## The fence trailer

`host-bash` appends a one-line trailer when a command hits the fence:

```
[sandbox] exit N; read-only host (project rw) — writes outside the project require elevated-bash
```

(or, when a mid-chain permission failure ends with exit 0: "an earlier
command in the chain hit a permission error; later commands may not have
run."). Read it as: the host is read-only except the project. Re-run the
failing segment via `elevated-bash` with a reason.

## Git

The project is a git work tree (auto-initialized if it wasn't one). Commit
before risky multi-file changes; `git diff` / `git checkout` are the
recovery path.

## Results

- `DENIED` (an elevated request was denied) → don't retry the same thing;
  adapt to the human's note.
- A cancelled/timeout result → the request died with its caller; re-issue if
  still needed.