EdgeSwarm Node — Linux Headless Provider
=========================================

Linux is supported as a headless/provider node only.

First-time setup:
    edgeswarm-node-setup

Setup signs in to your provider account, verifies MFA,
creates or recovers this devices wallet identity, saves
the authenticated session, prepares the protected systemd
credential, and starts the provider-node service.

Service:
    edgeswarm-node-headless@USER.service

Status:
    systemctl status edgeswarm-node-headless@USER.service

Logs:
    journalctl -u edgeswarm-node-headless@USER.service

Live console:
    edgeswarm-node-status

Press Ctrl+C to close the console. The EdgeSwarm node continues running under systemd.

Automatic updates (unified v1.8.1+)
----------------------------------------
The systemd updater timer checks the public release manifest. It keeps the
installed architecture and package format and verifies the artifact SHA256 against the approved HTTPS release catalog. A running provider must grant an atomic idle withdrawal
before installation. Replacement startup is fenced until validation succeeds.
The exact previous package and its recorded release hash are required for rollback. Neither provider
credentials nor wallet passwords are read by the root updater.

Status: systemctl status edgeswarm-node-updater.timer
Logs:   journalctl -u edgeswarm-node-updater.service
Check:  sudo /usr/lib/edgeswarm-node/edgeswarm-linux-auto-update.py --check-only

Older unified installations without an updater need a one-time manual upgrade
while their provider service is stopped. Do not change package format. Do not
remove update fences or transaction files during a failed update: inspect logs
and run the updater service to recover. Tar updates require Python's safe
archive extraction filter (a patched Python 3.10+ distribution is recommended).
