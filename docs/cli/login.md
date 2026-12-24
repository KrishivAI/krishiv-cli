# Sign in to a platform

`krishiv login`, `whoami` and `logout` are part of the `krishiv` binary from engine release 0.4.

## Sign in

```sh
krishiv login https://platform.example.com
```

The command prints a link and a code. Open the link in a browser and approve the request (it appears as
`krishiv CLI on <machine>`). If the link already carries the code, check that the console shows the same one;
otherwise the command asks you to enter the code on that page. It waits until you approve, deny or the code expires.

The address is `https://host[:port]`; a bare host means https. `http://` is accepted only for this machine:

```sh
krishiv login http://localhost:8470
```

Without an address, the command uses `KRISHIV_HOST`, else the address the profile signed in to before.

## Who am I

```sh
krishiv whoami
krishiv whoami --show-source
```

`whoami` prints your name, email, whether you are an organization admin, the platform, the profile and when the token
expires. `--show-source` also says where the address and the token came from. `--json` prints one JSON object.

## Sign out

```sh
krishiv logout
```

This revokes the token on the platform and then removes it from the file. If the platform cannot be reached, you stay
signed in and the command exits with 1; run it again later. If the command says the platform cannot revoke the token or
refused to, the token is removed from the file but may still be valid: end it on the console's token page.

## More than one platform

Each profile holds one sign-in. Name it with `-p`, or set `KRISHIV_PROFILE`. The default profile is `default`.

```sh
krishiv login https://platform.example.com -p work
krishiv whoami -p work
```

`KRISHIV_TOKEN` (see [Use in CI](#use-in-ci)) takes precedence over every profile. Unset it to use the stored sign-in
of a profile.

## Where the token is kept

In `~/.krishiv/credentials.json`, or the file `KRISHIV_CREDENTIALS` names. On Linux and macOS the file has mode 0600,
and the command refuses a file that other users can read. A folder the command creates for it has mode 0700; an
existing folder keeps its mode. On Windows the file has only the protection of the folder it is in. If you move the
file, choose a folder that only you can access. This build keeps tokens only in a file.

## Use in CI

Make a token in the console and pass it in two environment variables, from your CI's secret store. No file is written
and no `login` is needed.

```sh
export KRISHIV_HOST=https://platform.example.com
export KRISHIV_TOKEN="$PLATFORM_TOKEN"
krishiv whoami
```

Set both: `KRISHIV_TOKEN` without `KRISHIV_HOST` is an error. `logout` does not remove the variable or revoke that token.

To store a token in a profile instead, pipe it in (the first line of standard input):

```sh
krishiv login https://platform.example.com --token-stdin < token.txt
```

## Exit codes

| Code | Meaning |
|---|---|
| 0 | done |
| 1 | failed |
| 2 | wrong usage |
| 3 | not run: a rate limit or quota, or a compute that is not ready |
| 4 | not signed in, or denied |
| 5 | not found |
| 6 | conflict |

If `login` says the platform is not set up yet (exit code 1), run `krishiv platform init` on its machine
([setup](platform-setup.md)).

## Next steps

Run a statement on a platform compute (also from engine release 0.4). A new installation has a compute named
`default`.

```sh
krishiv sql --compute default -e 'SELECT 1'
```

`-f <PATH>` reads the statement from a file (`-` is standard input), `-w <WORKSPACE>` picks the workspace, and
`-o table|csv|json|jsonl` picks the output. `KRISHIV_COMPUTE` and `KRISHIV_WORKSPACE` set the defaults.

Then [work with a project](projects.md).
