# Set up a platform on one machine

The `krishiv platform` commands are part of the `krishiv` binary from engine release 0.4.

`krishiv platform` installs and runs a Krishiv platform on your own machine. It drives the platform's installer and
the command that the installation puts in its folder.

<!-- Recording: "Setup to first page" -->

## What you need

To run `setup`, the machine needs Linux or macOS and `curl`. The platform release it installs by default is 0.1.0,
whose installer also needs:

- Docker 24 or later, with Docker Compose 2
- 4 GB of memory and 10 GB of free disk in the installation folder
- `sha256sum` or `shasum`
- free ports 8470 (console and API) and 8471 (health and metrics), both on `127.0.0.1`
- a browser with passkeys on the same machine, to create the first account

## Install and open the first page

```sh
krishiv platform setup --open
```

This downloads the installer of the release, checks its SHA-256, and installs into `~/krishiv`
(`%USERPROFILE%\krishiv` on Windows, where only the other commands can be used). With `--open` it then opens the
setup page in your browser, where you create the first account. The console is at `http://localhost:8470`; use
`localhost`, not `127.0.0.1`.

Over SSH, or with no desktop, `--open` prints `no browser found` and exits with 4. The platform is installed. Print
the one-use setup link and open it in a browser that reaches the console as `http://localhost:8470`:

```sh
krishiv platform init --print-link
```

Options of `setup`:

- `--version <VERSION>`: the platform release to install, for example `0.1.0`.
- `--reuse`: keep an existing installation and its data, and start it. The release must be the installed one.

To see what a command would run, without running it:

```sh
krishiv platform setup --print
```

## Check, stop and start

```sh
krishiv platform status
```

It prints `ready: yes` or `ready: no`, the reasons when there are any, the version, the form, the state of setup and
the console address. Add `--json` for one JSON line.

```sh
krishiv platform stop
krishiv platform start
```

`stop` keeps the data. For an installation in the single-binary form, `start` and `stop` exit with 2: run
`platformd serve` under your service manager instead.

## The setup link again, or a lost passkey

```sh
krishiv platform init
krishiv platform init --recover
```

`init` prints a one-use setup link for the first admin. `--recover` makes one more organization admin, with a new
passkey. `init` also takes `--print-link`, `--no-link`, `--region <LABEL>` and `--cell <LABEL>`.

## Another folder

Every `platform` command takes `--dir <DIR>`. Without it, `KRISHIV_PLATFORM_DIR` names the folder, else `~/krishiv`.

```sh
krishiv platform status --dir /path/to/krishiv
```

On Linux and macOS, the command in the installation folder is run only if you or root own it, the installation
folder and its `bin` folder, and none of them is writable by the group or by others. A link is judged together with
what it points to. The `KRISHIV_TOKEN` variable is not passed to the command.

## Coming from a 0.1 installation

`status`, `start`, `stop` and `init` work on a 0.1 installation: they run `<folder>/krishiv`, the command 0.1
installed. There is no upgrade from 0.1. `setup` with another release on that folder exits with 3 and changes
nothing.

## Exit codes

| Code | `status`, `start`, `stop`, `init` | `setup` (the installer's codes) |
|---|---|---|
| 0 | done | done, or already installed |
| 1 | failed | a step failed |
| 2 | wrong usage | something is missing (the `missing:` line says what) |
| 3 | | an installation exists in the folder |
| 5 | no installation in the folder | |
| 64 | | the installer refused its arguments |
| 130 | interrupted | interrupted |

`setup` itself also exits with 1 when a download or the checksum check fails (nothing is installed), and with 2 for
a bad `--version` or on Windows. With `--open`, a successful install exits with the code of the page opening.

## Next

[Sign in from the command line](login.md).
