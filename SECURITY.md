# Security policy

Please do not report security problems in public issues. Use GitHub's private vulnerability reporting for this
repository (the "Report a vulnerability" button under the Security tab). We answer within three working days.

The token that `krishiv login` stores grants access to your platform account. It is kept in the operating
system's keychain where one is available, otherwise in a file only your user can read. `krishiv logout` revokes
it on the platform and removes it from the machine.
