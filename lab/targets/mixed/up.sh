#!/usr/bin/env bash
# The mixed-host target runs systemd services, a template unit with two instances,
# a socket unit whose service has not started, Docker containers with and without Compose
# labels, a Podman container, and one program running as a unit and as a container.
# Every process is the lab's own traffic server, so nothing can be told apart by its program.
# usage: up.sh <vm>     Idempotent.
set -euo pipefail
. "$(dirname "$0")/../../tests/lib.sh"
vm="${1:?usage: up.sh <vm>}"
ip="$(lab_ip "$vm")"
vm_ssh "$vm" "
  set -e
  export DEBIAN_FRONTEND=noninteractive
  if ! command -v docker >/dev/null || ! command -v podman >/dev/null; then
    apt-get update -qq >/dev/null
    apt-get install -y -qq docker.io podman >/dev/null 2>&1
  fi
  systemctl is-active -q docker || systemctl start docker
  # One image, made from the lab binary, so no registry is needed.
  docker image inspect infr-lab:local >/dev/null 2>&1 || tar -C /usr/local/bin -c infr-lab | docker import - infr-lab:local >/dev/null
  podman image exists infr-lab:local || tar -C /usr/local/bin -c infr-lab | podman import - infr-lab:local >/dev/null 2>&1

  serve='/infr-lab traffic serve'
  docker rm -f cache shop-web-1 shop-web-2 >/dev/null 2>&1 || true
  podman rm -f queue >/dev/null 2>&1 || true
  # Each runtime's container carries a made-up secret, which must never reach a record.
  docker run -d --name cache -e DB_PASSWORD=hunter2 infr-lab:local \$serve --name cache --instance cache-1 --listen 0.0.0.0:7010 >/dev/null
  for n in 1 2; do
    docker run -d --name shop-web-\$n --label com.docker.compose.project=shop --label com.docker.compose.service=web \
      infr-lab:local \$serve --name web --instance web-\$n --listen 0.0.0.0:7013 >/dev/null
  done
  podman run -d --name queue -e TOKEN=hunter2 infr-lab:local \$serve --name queue --instance queue-1 --listen 0.0.0.0:7012 >/dev/null

  cat > /etc/systemd/system/db@.service <<'UNIT'
[Service]
ExecStart=/usr/local/bin/infr-lab traffic serve --name db --instance %i --listen 127.0.0.1:%i
UNIT
  cat > /etc/systemd/system/echo.socket <<'UNIT'
[Socket]
ListenStream=7030
UNIT
  cat > /etc/systemd/system/echo.service <<'UNIT'
[Service]
ExecStart=/usr/local/bin/infr-lab traffic serve --name echo --instance echo-1 --listen 127.0.0.1:7031
UNIT
  systemctl daemon-reload
  for u in web cache; do systemctl stop \$u 2>/dev/null || true; systemctl reset-failed \$u 2>/dev/null || true; done
  systemctl restart db@7021 db@7022
  systemctl stop echo.service 2>/dev/null || true
  systemctl restart echo.socket
  systemd-run -q --unit=web /usr/local/bin/infr-lab traffic serve --name web --instance web-1 --listen $ip:7001
  # The same name as the Docker container above, as a unit on the host.
  systemd-run -q --unit=cache /usr/local/bin/infr-lab traffic serve --name cache --instance cache-0 --listen 127.0.0.1:7011
  sleep 1
  systemctl is-active -q web cache db@7021 db@7022 echo.socket
  [ \"\$(docker ps -q | wc -l)\" = 3 ] && [ \"\$(podman ps -q | wc -l)\" = 1 ]
" || fail "$vm: the mixed host did not come up"
echo "mixed host up on $vm"
