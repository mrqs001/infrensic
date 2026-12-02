# Security

## Reporting a vulnerability

Report it privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability**. Do not open a public issue for it.

Include what you did, what happened, and the release or commit you ran.

## What counts

Infrensic's installer runs as root, its agent reads the host it runs on, and its server holds tokens and telemetry. Reports of any of these are wanted in particular:

- a way to read or change another project's data, or to act without a token's scope;
- a credential that reaches a log, a process argument, an environment or another user's files;
- an install, upgrade, restore or uninstall step that touches something the installation does not own;
- telemetry accepted from a sender that should have been refused.

## Supported versions

Infrensic is a work in progress. Fixes go to the latest release only.
