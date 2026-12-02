#!/usr/bin/env bash
# Boots a two-node k3s cluster on lab VMs with one of three network setups.
# usage: setup.sh <iptables|cilium|istio> [--mem-mb M] [--fwd <host-port>:<guest-port>]...
# kubectl always runs inside the server node (`lab/k8s/kc.sh`), so no script can reach another cluster.
set -euo pipefail
. "$(dirname "$0")/../vm/lib.sh"
K3S_VERSION="v1.36.6+k3s1"
CILIUM_VERSION="1.20.5"
ISTIO_VERSION="1.32.0"

flavor="${1:?usage: setup.sh <iptables|cilium|istio> [--mem-mb M] [--fwd H:G]...}"; shift
mem=4096; fwds=()
while [ $# -gt 0 ]; do
  case "$1" in
    --mem-mb) mem="$2"; shift 2 ;;
    --fwd) fwds+=(--fwd "$2"); shift 2 ;;
    *) die "unknown option $1" ;;
  esac
done
case "$flavor" in iptables|cilium|istio) ;; *) die "unknown flavor $flavor" ;; esac

# A cluster built for another flavor is thrown away, never converted.
if [ -f "$STATE/k8s-flavor" ] && [ "$(cat "$STATE/k8s-flavor")" != "$flavor" ]; then
  "$VM_DIR/down.sh" k3s-1 >/dev/null; "$VM_DIR/down.sh" k3s-2 >/dev/null
fi
"$VM_DIR/up.sh" k3s-1 trixie 21 --cpus 4 --mem-mb "$mem" --disk-gb 40 "${fwds[@]}" >/dev/null
"$VM_DIR/up.sh" k3s-2 trixie 22 --cpus 4 --mem-mb "$mem" --disk-gb 40 >/dev/null
echo "$flavor" > "$STATE/k8s-flavor"

nic() { vm_ssh "$1" "ip -o -4 addr show | awk '/10\\.77\\.0\\./ {print \$2; exit}'"; }
nic1="$(nic k3s-1)"; nic2="$(nic k3s-2)"

server_flags="--node-ip 10.77.0.21 --tls-san 127.0.0.1 --disable traefik --disable servicelb --disable metrics-server"
agent_flags="--node-ip 10.77.0.22"
if [ "$flavor" = cilium ]; then
  server_flags+=" --flannel-backend=none --disable-kube-proxy --disable-network-policy"
else
  server_flags+=" --flannel-iface $nic1"
  agent_flags+=" --flannel-iface $nic2"
fi

if ! vm_ssh k3s-1 'systemctl is-active -q k3s'; then
  vm_ssh k3s-1 "curl -sfL https://get.k3s.io | INSTALL_K3S_VERSION='$K3S_VERSION' sh -s - server $server_flags >/dev/null 2>&1"
fi
token="$(vm_ssh k3s-1 cat /var/lib/rancher/k3s/server/node-token)"
if ! vm_ssh k3s-2 'systemctl is-active -q k3s-agent'; then
  vm_ssh k3s-2 "curl -sfL https://get.k3s.io | INSTALL_K3S_VERSION='$K3S_VERSION' K3S_URL=https://10.77.0.21:6443 K3S_TOKEN='$token' sh -s - agent $agent_flags >/dev/null 2>&1"
fi
kc() { vm_ssh k3s-1 "k3s kubectl $(printf '%q ' "$@")"; }

if [ "$flavor" = cilium ] && ! kc -n kube-system get ds cilium >/dev/null 2>&1; then
  vm_ssh k3s-1 "
    set -e
    v=\$(curl -fsSL https://raw.githubusercontent.com/cilium/cilium-cli/main/stable.txt)
    curl -fsSL -o /tmp/cilium.tgz https://github.com/cilium/cilium-cli/releases/download/\$v/cilium-linux-amd64.tar.gz
    tar -xzf /tmp/cilium.tgz -C /usr/local/bin cilium
    echo \$v > /root/cilium-cli.version
    KUBECONFIG=/etc/rancher/k3s/k3s.yaml cilium install --version $CILIUM_VERSION \
      --set kubeProxyReplacement=true --set k8sServiceHost=10.77.0.21 --set k8sServicePort=6443 \
      --set devices=$nic1 --set operator.replicas=1 >/dev/null
    KUBECONFIG=/etc/rancher/k3s/k3s.yaml cilium status --wait --wait-duration 10m >/dev/null"
fi

# Both nodes Ready, each on its lab address.
deadline=$((SECONDS + 600))
until [ "$(kc get nodes --no-headers 2>/dev/null | grep -cw Ready)" -eq 2 ]; do
  [ $SECONDS -lt $deadline ] || die "the cluster did not become Ready within 10 minutes: $(kc get nodes --no-headers 2>&1 | tr '\n' ';')"
  sleep 5
done
[ "$(kc get nodes -o jsonpath='{.items[*].metadata.name}' | tr ' ' '\n' | sort | tr '\n' ' ')" = "k3s-1 k3s-2 " ] || die "unexpected node names"
[ "$(kc get nodes -o jsonpath='{.items[*].status.addresses[?(@.type=="InternalIP")].address}' | tr ' ' '\n' | sort | tr '\n' ' ')" = "10.77.0.21 10.77.0.22 " ] \
  || die "nodes are not on their lab addresses"
kc -n kube-system wait --for=condition=Ready pod -l k8s-app=kube-dns --timeout=300s >/dev/null

if [ "$flavor" = istio ]; then
  # istioctl install is safe to repeat, so an install that was cut short is finished here.
  kc -n istio-system get deploy istiod >/dev/null 2>&1 || vm_ssh k3s-1 "
    set -e
    curl -fsSL -o /tmp/istio.tgz https://github.com/istio/istio/releases/download/$ISTIO_VERSION/istio-$ISTIO_VERSION-linux-amd64.tar.gz
    tar -xzf /tmp/istio.tgz -C /tmp istio-$ISTIO_VERSION/bin/istioctl
    install /tmp/istio-$ISTIO_VERSION/bin/istioctl /usr/local/bin/istioctl
    KUBECONFIG=/etc/rancher/k3s/k3s.yaml istioctl install --set profile=minimal -y >/dev/null"
  kc -n istio-system wait --for=condition=Available deploy/istiod --timeout=300s >/dev/null
fi

{
  echo "flavor=$flavor"
  echo "k3s=$(kc version -o json 2>/dev/null | jq -r .serverVersion.gitVersion)"
  echo "kernel=$(cat "$STATE/vms/k3s-1/uname")"
  [ "$flavor" = cilium ] && echo "cilium=$CILIUM_VERSION cli=$(vm_ssh k3s-1 cat /root/cilium-cli.version)"
  [ "$flavor" = istio ] && echo "istio=$ISTIO_VERSION"
  true
} > "$STATE/k8s-versions"
echo "cluster up: $(tr '\n' ' ' < "$STATE/k8s-versions")"
