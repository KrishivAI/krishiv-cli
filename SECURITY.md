# Security policy

Please do not report security problems in public issues. Use GitHub's private vulnerability reporting for this
repository (the "Report a vulnerability" button under the Security tab). We answer within three working days.

The token that `krishiv login` stores grants access to your platform account. It is kept in a file,
`~/.krishiv/credentials.json` (`KRISHIV_CREDENTIALS` moves it). On Linux and macOS the file is readable only by
your user (mode 0600, in a 0700 folder), and a credentials file that others can read is refused. On Windows the
file has no access list of its own: it is protected by the default access of your user profile folder. The
operating system's keychain is not used yet. `krishiv logout` revokes the token on the platform and removes it
from the machine. If the platform cannot be reached, answers with a server error or asks the client to slow down,
the token is kept so that `logout` can be run again; if it refuses the revocation for good (for example a 403), the
token is removed from the machine, `logout` exits with status 1 and the token must be ended in the console.
