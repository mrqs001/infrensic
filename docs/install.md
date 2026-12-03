# Install Infrensic and open your first dashboard

Use the Linux x86-64 release on Ubuntu 24.04 with systemd, Docker Engine or rootful Podman using systemd on cgroup v2, at least 5 GiB of available memory and 64 GiB of free space under `/var/lib`. The server and page run on the host. The selected runtime runs the two databases. The first agent observes this host. The example project is `orchard`. Use the `service.name` your app already sends as the project name.

## Start the server

Download `infrensic-linux-x86_64.tar.gz` from this repository's Releases page on GitHub. Copy the publisher's 64-digit SHA-256 from the release notes for that version and use it in place of `PUBLISHER_SHA256` below. Run this block as the dashboard owner from the download directory. It verifies a private copy and keeps the verified bundle in a root-owned directory for later commands.

```sh
release=$(sudo /bin/sh -eu -c '
  expected=$1
  case "$expected" in *[!0-9a-f]*|"") echo "Supply the publisher SHA-256." >&2; exit 1 ;; esac
  [ "${#expected}" = 64 ] || { echo "Expected a 64-digit SHA-256." >&2; exit 1; }
  dest=$(mktemp -d /var/tmp/infrensic-release.XXXXXXXX)
  cleanup() { rm -rf "$dest"; }
  trap cleanup EXIT
  cd "$dest"
  cat >archive
  printf "%s  archive\n" "$expected" | sha256sum --strict -c - >&2
  tar --no-same-owner -xzf archive
  ./infrensic/install verify >&2
  rm archive
  chmod -R go-w infrensic
  chmod 0755 "$dest"
  trap - EXIT
  printf "%s/infrensic\n" "$dest"
' sh 'PUBLISHER_SHA256' <infrensic-linux-x86_64.tar.gz) &&
cd "$release" &&
sudo ./install server --project orchard &&
infr projects
```

Later commands run from that same verified bundle. Systemd may remove files under `/var/tmp` that are 30 days old. Keep the archive and the publisher SHA-256, and run the block again with a later command in place of the last two lines when the bundle is older than that.

On a clean host, run `sudo apt-get update`, then install either `docker.io` and start it with `sudo systemctl enable --now docker`, or install `podman`. The first server install chooses Docker when `docker.service` is loaded and the local socket at `/run/docker.sock` answers as Docker Engine. Otherwise it checks for rootful Podman. The inventory records this choice. Later commands require the same runtime. Older inventories use Docker. The Podman path invokes `/usr/bin/podman` directly and needs no Podman socket or service. Rootless Podman and the `podman-docker` shim are not used.

Rerunning the same release resumes the installation. A listener change probes a changed address before switching and keeps the original environment until the candidate answers. After interruption, rerun the server command as the original owner to recover the previous listeners. Keep its receipt. It names the page, the owner's login file, the project token, the CA and the inventory.

## Add the exporter

Choose the address **from the collector's network**. For a systemd collector on the server use `127.0.0.1:4318`. If its own receiver already owns that port, choose another, for example `--otlp-listen 127.0.0.1:14318 --otlp-name 127.0.0.1`. For Docker, use the host gateway of the collector's bridge (see its network with `docker network inspect NETWORK`). For Kubernetes, use a private node or pod-bridge address routed from that pod. A container's or pod's loopback reaches itself.

Set the two flags on the server install, or rerun it as the original owner to change them. For example, on a host whose Docker bridge is 172.17.0.1, run the following. Choose a DNS name only if the collector can resolve it to that interface. Changing a listener restarts the server and its local agent.

```sh
sudo /opt/infrensic/current/install server --project orchard --otlp-listen 172.17.0.1:4318 --otlp-name 172.17.0.1
```

In all three cases merge the `extensions` and `exporters` definitions from `collector/mirror.yaml` into the collector's configuration. Append `bearertokenauth/infrensic` to `service.extensions`. Append `otlphttp/infrensic` to each existing app pipeline's exporter list. For example, a collector with a `debug` exporter would end up with the following lists. Keep your receivers, processors, other extensions and exporters.

```yaml
service:
  extensions: [bearertokenauth/infrensic]
  pipelines:
    metrics: {receivers: [otlp], exporters: [debug, otlphttp/infrensic]}
    logs:    {receivers: [otlp], exporters: [debug, otlphttp/infrensic]}
    traces:  {receivers: [otlp], exporters: [debug, otlphttp/infrensic]}
```

The mirror sends protobuf over HTTPS with gzip. Two consumers drain a queue of 50 requests. A request times out after 10 seconds, retries end at 60 seconds, and a full mirror queue drops its own data. Before editing, save the exact current collector configuration and its metadata. For a file managed on the host, use a root-only shell (`sudo /bin/sh`), set `config` to its actual absolute path, and use the following commands. Record the printed backup directory and keep it through the rollout. Edit the resolved target so the collector configuration link stays in place. For a configuration managed in Git, record the deployed revision and make the mirror a separate commit.

```sh
saved=$(mktemp -d /root/collector-before-mirror.XXXXXXXX) &&
  target=$(realpath -e -- "$config") && [ -f "$target" ] &&
  ln -s -- "$target" "$saved/target" &&
  cp -a -- "$target" "$saved/before" &&
  printf 'Collector backup %s\n' "$saved"
```

**Systemd.** Check `systemctl cat otelcol-contrib.service` for an existing drop-in named `infrensic.conf` and for the two credential names. Stop at a collision. In the root shell, set `saved` to the backup directory above. Run this block after substituting the collector's actual unit name. Adjust the copied drop-in's endpoint before the reload.

```sh
(
set -eu
dir=/etc/systemd/system/otelcol-contrib.service.d
drop=$dir/infrensic.conf
[ ! -L "$dir" ] || { echo "Drop-in directory is a link: $dir"; exit 1; }
if [ ! -d "$dir" ]; then mkdir -m 0755 "$dir"; touch "$saved/created-dir"; fi
[ ! -e "$drop" ] && [ ! -L "$drop" ] || { echo "Drop-in already exists: $drop"; exit 1; }
cp -- /opt/infrensic/current/collector/systemd.conf "$saved/infrensic.conf"
ln -sT "$saved/infrensic.conf" "$drop"
)
```

Run `systemctl daemon-reload` and restart the collector once the drop-in and mirror configuration are ready. Keep a copy of the deployed app configuration as `$saved/with-mirror` for the inverse below.

**Standalone container.** Record the current Compose revision or save its file and metadata alongside the collector configuration. Inspect its environment and mounts for collisions with the example names and paths. Create a **new** private staging directory with `staged=$(mktemp -d /etc/otelcol/mirror.XXXXXXXX)` and record its name. Copy the receipt's token there as `ingest.token`, mode 0600, owned by the deployed collector UID. Copy the public `ca.pem` alongside it. Merge the read-only mounts and environment from `collector/container.yaml` into the existing Compose service, substituting the new directory and receipt endpoint, and recreate that service. For a plain Docker container, add the following arguments to the command that recreates it.

  ```sh
  --mount type=bind,src="$staged"/ingest.token,dst=/infrensic/ingest.token,readonly \
  --mount type=bind,src="$staged"/ca.pem,dst=/infrensic/ca.pem,readonly \
  -e INFR_TOKEN_FILE=/infrensic/ingest.token -e INFR_CA_FILE=/infrensic/ca.pem \
  -e INFR_OTLP_ENDPOINT=https://172.17.0.1:4318
  ```

**Kubernetes.** Work in the deployed collector's cluster and namespace. Record the kubeconfig context, namespace UID, current Deployment and collector ConfigMap in a fresh private directory on the trusted machine. The example creates two new objects and records each UID returned by the API. Keep the directory after a partial failure.

```sh
saved=$(mktemp -d) && printf 'Collector rollback directory %s\n' "$saved"
(
set -eu
umask 077
kubectl config current-context >"$saved/context"
kubectl get namespace orchard -o jsonpath='{.metadata.uid}' >"$saved/namespace-uid"
kubectl -n orchard get deployment/otel-collector -o yaml >"$saved/deployment.yaml"
kubectl -n orchard get configmap/otel-collector-config -o yaml >"$saved/collector.yaml"
found=$(kubectl -n orchard get secret/infr-token configmap/infr-ca --ignore-not-found -o name)
[ -z "$found" ] || { echo "Mirror name already in use: $found"; exit 1; }
kubectl -n orchard create secret generic infr-token --from-file=ingest.token=/private/ingest.token \
  -o jsonpath='{.metadata.uid}' >"$saved/secret.uid"
kubectl -n orchard create configmap infr-ca --from-file=ca.pem=/private/ca.pem \
  -o jsonpath='{.metadata.uid}' >"$saved/ca.uid"
)
```

Proceed after both creations succeed. Merge `collector/pod.yaml` into the existing container in the workload. Check for occupied environment names, volume names and mount paths. Preserve existing mounts, pipeline entries and security settings. Choose the routed endpoint and an `fsGroup` appropriate to the existing collector. If the group would affect other mounted volumes, stop and review their access first. Apply the mirror through the workload's configuration manager, record its revision, and wait for `kubectl -n orchard rollout status deployment/otel-collector`.

Check the systemd collector with `sudo /usr/local/bin/infr doctor --project orchard`. For a local container, obtain its current PID and run the installed doctor on the server.

```sh
pid=$(docker inspect -f '{{.State.Pid}}' otel-collector) &&
  sudo /usr/local/bin/infr doctor --project orchard --collector-pid "$pid"
```

For a local pod, use the collector PID reported by the node runtime. Doctor checks the mounted files under the collector's filesystem UID, GID and supplementary groups, compares their fingerprints with the installation CA and live project tokens, and probes the TLS listener from its network namespace. The host probe uses the installation CA and sends an empty unauthenticated request. Use the private IP endpoint when a name resolves only inside the pod. The pod example mounts individual files using `subPath`. Roll out new pods after changing either credential.

On a remote collector with Python, run the verified release's `check.py` **inside the collector** as its deployed unprivileged user, with that user's mounts and network. For example, with the verified script mounted read-only at `/opt/infrensic-check/check.py`, use `python3 -IB /opt/infrensic-check/check.py "$INFR_OTLP_ENDPOINT" "$INFR_CA_FILE" "$INFR_TOKEN_FILE"`. It sends the ingest bearer over TLS using the provisioned CA. For a minimal remote image, send a known app request through the running collector and check the new arrival on the server.

Where the firewall needs a change, inspect its persistent and active rules first (`ufw show added` and `ufw status numbered` on UFW). Match interface, protocol, source, destination and port. Leave an existing allowance in place. For a new rule, save the current configuration and metadata with the firewall's configuration manager, add a separate named change restricted to that tuple, and record its ID and before/after text. Undo by reverting only that recorded change after checking the live rule still matches. Stop if its ownership is ambiguous.

**Undo the mirror.** Revert the mirror commit in the app's configuration manager. For a host-managed configuration, compare the live configuration to the saved deployed copy. If it still matches, copy `$saved/before` back with `target=$(realpath -e -- "$config") && [ "$target" = "$(readlink -- "$saved/target")" ] && cp -a --remove-destination -- "$saved/before" "$target"` in the same root shell. If another edit landed, merge just the mirror changes out of the current file. For systemd, set `dir` and `drop` to the paths from the creation block, then remove the drop-in only when `[ "$(readlink -- "$drop")" = "$saved/infrensic.conf" ]`. Remove its empty directory with `rmdir` only if `$saved/created-dir` exists. Run daemon-reload and restart the collector. For Compose, restore the saved service definition and recreate the service. Then, with `staged` set to the recorded staging directory, run `rm -- "$staged/ingest.token" "$staged/ca.pem" && rmdir -- "$staged"`. The directory was new, so `rmdir` refuses if anything else was put there. Keep the original receipt files.

For Kubernetes, revert the workload and ConfigMap mirror edit using the recorded revision and saved manifests. Wait for rollout and check the previous exporter. From the trusted machine set `saved` to the original rollback directory. The API checks the recorded UID on each deletion, including when a name has been reused. [kubectl delete implementation](https://github.com/kubernetes/kubectl/blob/master/pkg/cmd/delete/delete.go)

```sh
(
set -eu
[ "$(kubectl config current-context)" = "$(cat "$saved/context")" ] || { echo "Cluster context changed"; exit 1; }
[ "$(kubectl get namespace orchard -o jsonpath='{.metadata.uid}')" = "$(cat "$saved/namespace-uid")" ] || { echo "Namespace changed"; exit 1; }
remove_created() {
  [ -s "$saved/$2" ] || return 0
  uid=$(cat "$saved/$2")
  printf '{"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":"%s"}}' "$uid" |
    kubectl delete --raw "/api/v1/namespaces/orchard/$1" -f - >/dev/null
}
remove_created secrets/infr-token secret.uid
remove_created configmaps/infr-ca ca.uid
)
```

## Check the app and open its page

Send requests to your app. Let its collector export the three signals. On the server run:

```sh
sudo infr doctor --project orchard
infr discover orchard
infr generate orchard
infr dashboard verify orchard overview
```

Doctor prints the sender and the last server receive time for each signal. Send a known request first if the app has been idle for five minutes. Discover names the sources and the parts they belong to. Generate writes the landing from those sources. A hand-edited landing stays yours. Verify reads the panels and gives their values. Compare a count over the same window and routes with your app's own count.

Open `http://127.0.0.1:7480/?view=board&project=orchard&dash=overview` and sign in by pasting the token or choosing the login file from the receipt (or open the URL printed by `infr-server ui-link`). The browser strips `#token=` from the address bar and keeps the session in local storage across reloads and new tabs until you click **Sign out**. From a workstation, forward the port with `ssh -NT -o ExitOnForwardFailure=yes -L 127.0.0.1:7480:127.0.0.1:7480 HOST`. Copy the owner's `~/.config/infrensic/console.token` over authenticated SSH to a private 0600 file on that workstation. The API and databases stay on the server's loopback.

## Observe a second host

Choose the server's private address reachable by the second host. Rerun the same release on the server, as the original owner. The default gateway is loopback. Supply both flags to change it.

```sh
sudo ./install server --project orchard --gateway-listen 10.77.0.71:7443 --gateway-name 10.77.0.71
sudo ./install join --to /run/infrensic/second.join
```

Allow the second host to reach just this address and port. Transfer the one-use ticket over authenticated SSH to a root-owned 0700 directory on the second host. For example, after running `sudo install -d -m 0700 /run/infrensic` on the second host, `sudo cat /run/infrensic/second.join | ssh HOST 'sudo -n sh -c "umask 077; set -C; cat > /run/infrensic/second.join"'`. Remove the server's transfer copy. The ticket expires in ten minutes. On the second host run the first section's block with the same archive and publisher SHA-256, with this command in place of its last two lines:

```sh
sudo ./install agent --server https://10.77.0.71:7443 --join-file /run/infrensic/second.join
```

The agent checks the CA fingerprint before sending the ticket and creates its key locally. The installer enrols with its own private copy of the ticket and removes your file only after that copy enrolled. It keeps a file that is not a ticket, and a ticket that the gateway refused. It appears on the map under its own producer ID. It needs systemd and the release binaries. It uses up to 256 MiB and a quarter core. A spent or expired ticket needs a new `install join`. A CA mismatch means the ticket belongs to another server. Check the URL with the server owner.

The agent sends workload inventory, addresses, connection metadata and resource samples to the gateway. Its private key stays on its host. The collector separately sends its ingest bearer, metric attributes, log bodies and traces to the OTLP listener over verified TLS. Doctor's local collector check keeps the mounted bearer on the host. A remote authenticated check sends that collector's ingest bearer to the configured endpoint. On either host, `sudo systemctl disable --now infrensic-agent` stops host observation across reboot. Undo the collector change above to stop app exports.

## Read doctor

Run `sudo infr doctor` on the server. Add `--project orchard` for telemetry, or `--collector-unit NAME.service` if the systemd collector has a different name. Exit 0 means the checks passed, 1 means a fault was found, and 5 means a check could not establish the answer. `--json` carries the same status. During a fenced storage operation, plain doctor checks server readiness and says when to recheck agent delivery after admission opens.

| What doctor found | What to do |
|---|---|
| The collector cannot reach its OTLP listener | Check the URL, listener address, route and firewall from its network. |
| The collector does not trust the listener | Restore the receipt's public CA in the collector and reload. A certificate name mismatch needs the name in the receipt. |
| The token is wrong or revoked | Mount the live ingest token for this project and reload. |
| A signal's last arrival is over five minutes old (not known) | Send a known request to the app and rerun. If the signal stays old, check its receiver and append the mirror to its exporter list. For a remote collector run the mounted-file check there. |
| PostgreSQL or ClickHouse is stopped | Start the named unit and check its journal. The dependent reads resume when the store is ready. |
| The latest acknowledged host record or sample is over five minutes old | Check both agent spools and the gateway. Doctor checks the observation time of the exact acknowledged sequence in the latest enrolled run. |
| Coverage or an acknowledgement time is unknown | Check agent delivery and the clock. Doctor needs a reading for this producer. |
| The current server invocation failed at its memory limit | Check the server journal and retry the interrupted question over a shorter window. An earlier OOM after which the server recovered is reported as history. |
| Data reached 80% of its budget | Check used and free space under `/var/lib/infrensic` and extend the disk or free space. The default budget is 64 GiB. |
| Permission needed | Run with sudo on the server so doctor can inspect the installed files and running limits. |

## Take a cold backup

Choose a new directory on a private disk, outside the installation. Every parent must be root-owned and writable only by root. Allow space for both databases, the agent spools, the release and the configuration. The archive contains the installation CA, passwords and owner login. Protect copies and transfers as you protect those credentials.

```sh
sudo install -d -m 0700 /srv/infrensic-backups
sudo ./install backup --to /srv/infrensic-backups/before-change
```

The installer stops the local agent and gateway, records the published K and both schema markers, stops both databases and copies their files together. No Infrensic service can start until the copy is sealed, also after a reboot. The copy stops at a mounted filesystem, a special file or a file that changes during the copy. The manifest includes the release, pinned images, numeric ownership, modes and SHA-256 checksums. The installer seals the backup after it checks the required files and the saved layout. The last file written is `complete`. Keep the entire backup directory together.

The installer prints a SHA-256 line: **keep that value apart from the backup**, for example in your password manager. Restore asks for it. A copy changed by anyone who could write the backup, with every checksum recomputed, does not have that value.

Each service is again running or stopped, enabled or disabled, as it was before the backup. The installer prints the elapsed pause. Allow minutes for large stores. Collectors queue within their configured limits during the pause. The same command on an agent-only host saves its identity and spools while observation is stopped. If publication fails, the installer releases the service inhibitors and restores the saved service states. Free space on the backup disk and rerun the same command with the same destination. An upgrade takes a fresh cold copy on retry so it includes intervening writes. If power failed while a staging directory was being created, the installer may have recorded its path before it could record its inode. Move the named directory aside on the same disk, keep it for inspection and rerun the original command. If a different disk is now mounted at that destination, the installer stops and says so.

## Upgrade

Before upgrading a server from one of the three predecessors, take an offline snapshot of the host and all its data disks if you may need to return to it. Verify and unpack the newer release as in the first section. From that bundle run the following with a new backup destination.

```sh
sudo ./install upgrade --backup-to /srv/infrensic-backups/before-upgrade
```

Allow a cold-copy pause plus time and free disk space for store conversion. The old release stays under `/opt/infrensic/releases`. The binaries and page switch together. Both database images keep their installed digests. The installer reports the gateway PID and its storage preparation stages. Ingress and dashboard writes resume when its authenticated records read and `infr doctor` pass. Each service is then running or stopped, enabled or disabled, as before the upgrade. An agent you disabled stays disabled, and doctor does not count it as a fault. On an agent-only host the command stops observation, saves the identity and spools, and starts the new observer if it was running.

After an interruption rerun the identical command from the same bundle. Keep its backup destination. The installer records which step finished and recognises the complete backup from that operation. Writes stay paused until the new gateway has passed its checks, also when the gateway itself stopped during the conversion. If another gateway holds the stores, stop that gateway before retrying.

## Restore a backup

From a bundle with the lifecycle commands, run the following with the SHA-256 that you kept when the backup finished. On a replacement host install the runtime recorded in the backup and provide the original login account with the same numeric UID, home and login-file groups. Restore makes the service account. Fence the original host first so two copies of the enrolled identity cannot send. An agent-only backup belongs on its original host.

```sh
sudo ./install restore /srv/infrensic-backups/before-change --expect-sha256 SHA256
```

Restore runs no program from the backup. The backup's release must be the release of this bundle or an older release that it descends from. A newer backup needs its own release or a newer one. Restore takes that release's code from this bundle, from `/opt/infrensic/releases`, or from a separately verified copy of that release given with `--release-dir DIR`. That directory and its parents must be owned by root and writable only by root. The release must match the release that the backup names.

A backup made before this manifest format needs its earlier reader. Restore names the verified installer to use on an isolated recovery host, `7d22a2b` for the original format or `67c00ae` for the format that recorded service states. Keep the original backup and its independently retained seal.

Restore verifies the seal, every archived member and the saved inventory before it stops a service. It sets each owner, mode and link from its own table, and refuses a backup that has a different one. It writes the service settings, such as the database images, from the saved inventory and this release. Leave free space under `/var/lib` for the staged backup.

The installation then pauses for the tree replacement and service checks. The previous configuration, data and release stay on the same disks until the restored installation passes its checks. If a check or unit installation fails, restore puts the original trees, units, network and service states back. Recovery checks the installation label and network ID before removing a candidate network. A restore that stops before it replaces the trees removes its staging and anything it added, such as the service account on an empty host. If restore stops between these points, rerun the same command: it continues or puts the previous installation back.

Writes stay closed until the restored installation passes its checks. The restore then records that it is complete. Keep the printed backup seal. After completion the inventory retains the operation ID and seal. Repeating the restore with that seal reports the completed operation and preserves later writes, including after another backup. Server releases before the write pause (including `622c96d`, `34df884` and `4991662`) cannot hold telemetry, agent records and dashboard edits through these checks. Restore refuses those targets before staging or stopping a service.

The matching release, configuration, private keys, owner login, databases and spools come from the backup. Restore prints the recovery time and K. All acknowledgements, telemetry, token changes and dashboard edits after that recovery point are lost. Check revocations made since the backup before restoring external access. To replace a different installation explicitly, append `--replace-installation`.

## Go back after upgrading

For a server release from before the write pause, recover the offline host snapshot with the original host fenced. For releases that support the write pause and for agent-only hosts, use the exact `sudo …/install restore … --expect-sha256 …` command printed by upgrade. It runs the lifecycle installer of the new release and restores the **entire pre-upgrade backup**, including its original release from `/opt/infrensic/releases`. Writes stay closed until the old release passes its checks. A failed upgrade keeps new writes paused. After a successful upgrade, take a fresh backup of the current state before going back if you need to keep changes since the old K. Going back costs the same pause as restore.

## Uninstall

Remove the collector exporter and undo its mounts, systemd drop-in and firewall changes as described above. Reload the collector. Keep the unpacked bundle outside `/opt/infrensic` for these commands.

```sh
sudo ./install uninstall
```

If removal is interrupted, rerun the same command from the unpacked bundle, with the original purge or keep-data choice. Keep the root-owned removal journal at `/etc/.infrensic-uninstall.json` until the command finishes.

Observation and ingestion stop until reinstall. The command removes the installed units, containers, network, CLI link and releases. It lists the retained state, including `/var/lib/infrensic`, `/etc/infrensic`, the owner login and the service account. Run the same release's original `install server` command as the original owner to resume. On an agent-only host use its original `install agent` command with the enrolled identity.

```sh
sudo ./install uninstall --purge
```

The installer stops before it changes a unit, drop-in, slice or container that it cannot prove belongs to this installation. Move the other one aside, then rerun the command. If the installer reports a missing, invalid or mismatched inventory, stop. From a trusted backup of this host compare the installation ID in the inventory with the root-owned `/var/lib/infrensic/.infrensic-id` and the producer with `/var/lib/infrensic/agent/identity/producer-id`. Restore the matching inventory as root with mode 0600. For a predecessor without a marker, check the enrolled producer and the server’s `INSTALL_ID` in `/etc/infrensic/install.env`. If you cannot establish that match, keep both trees and recover from a known complete backup on a fresh machine.

Purge lists the data to erase and waits for the project name (on an agent-only host, the producer ID). It also removes the credentials, inventory, installed account and unused Docker image pins that this installation pulled. On Podman, purge retains unlabelled registry images in the local image store. External backups survive. Purge ends data collection until a fresh install or restore. The verified bundle under `/var/tmp` is yours. Remove it with `sudo rm -r` on that directory after purge.

One thing stays until the next boot and is not Infrensic's to remove: the kernel mounts `tracefs` at `/sys/kernel/debug/tracing` by itself the first time a program opens that directory, and the agent's probes are such a program. It holds no data of the installation.
