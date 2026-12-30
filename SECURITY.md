# Security

## Reporting a vulnerability

Report it privately through GitHub: **Security** tab of this repository, **Report a
vulnerability**. Do not open a public issue.

Include the affected part (host, relay, Android app, web client), the version, and the steps to
reproduce. Expect a first answer within a week. Fixes are published as a new release; hosts
install it through the signed self-update.

## Supported versions

Only the latest release gets fixes.

## Scope

In scope: the code in this repository and the release files built from it.

- Reading or changing a session's screen, input, files or tunnels without a paired device key
- Pairing a device without the pairing code or an already paired device
- Getting a host to install an update that is not signed with its release key
- Anything the relay can learn or change beyond what [Encryption](README.md#encryption) says

Out of scope: a relay or web client that someone else deployed and changed, denial of service
against a relay without `RELAY_KEY`, and findings that need a device that is already paired or
access to the host's user account.
