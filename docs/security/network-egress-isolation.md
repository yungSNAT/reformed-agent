# Network Egress Isolation for Docker Deployments

The default Docker Compose profile runs Reformed Agent on Compose's default
bridge network (not `network_mode: host`), isolating the container network
namespace from the host whilst keeping outbound NAT egress available. Linux
capabilities are dropped to the set needed for `/data` ownership, `tini`
signal forwarding and privilege drop. For stricter production-like
deployments, segment the container network so Hermes can reach only the
services it needs.

This is primarily defense in depth against prompt injection that tries to
exfiltrate data through terminal tools such as `curl`, `wget`, or raw HTTP
clients.

## Threat Model

The terminal backend is the primary execution boundary. If a malicious command
does execute inside the container, network egress isolation adds a second
control: the command cannot reach arbitrary external endpoints unless that
traffic is explicitly routed through an allowlisted path.

## Architecture

```text
Docker network: internal, no internet

  gateway
          |
          v

Docker network: egress, internet-capable

    egress-proxy  --->  allowlisted hosts
```

Use two Docker networks:

- `internal`: bridge network with `internal: true`; no default internet route.
- `egress`: bridge network with outbound access; attach only services that need
  platform APIs, model APIs, or update endpoints.

The `gateway` service runs the gateway only. The dashboard listens on loopback
only, so a browser on the host cannot open one that runs in the gateway
container. Do not start it there with `docker compose exec`, which also skips
the entrypoint and runs it as root. Run it in
[its own container](../../website/docs/user-guide/docker.md#running-the-dashboard)
when you need it.

## Upgrading an existing override

The Compose file has no `dashboard` service. With the old Compose files
still in place, stop the separate dashboard with `docker compose stop dashboard`
and remove that stopped container with `docker compose rm dashboard`. Keep
the profile directory and its bind mount. Remove the whole `dashboard` service
from your override before starting the new version. A leftover network
stanza for that service has no image or build definition.

If you have already updated the files, remove the stanza and stop the old
dashboard container by name before starting the gateway. Check the rendered
configuration with `docker compose config --services`. The example below
should list only `gateway`.

## Compose Override

Create `docker-compose.override.yml` next to the repository compose file:

```yaml
networks:
  internal:
    driver: bridge
    internal: true
  egress:
    driver: bridge

services:
  gateway:
    networks:
      - internal
    environment:
      - HTTP_PROXY=http://egress-proxy:3128
      - HTTPS_PROXY=http://egress-proxy:3128
      - NO_PROXY=localhost,127.0.0.1

  egress-proxy:
    image: ubuntu/squid:7.2-26.04_stable
    networks:
      - internal
      - egress
    volumes:
      - ./config/squid-allowlist.conf:/etc/squid/conf.d/allowlist.conf:ro
    restart: unless-stopped
```

Attach the gateway to `internal` only. If it also joins `egress`, a command can
skip the proxy and reach any host. The proxy joins both networks and is the only
way out.

## Allowlist

Example `config/squid-allowlist.conf`:

```text
acl allowed_hosts dstdomain api.openai.com
acl allowed_hosts dstdomain api.anthropic.com
acl allowed_hosts dstdomain openrouter.ai
acl allowed_hosts dstdomain generativelanguage.googleapis.com
acl allowed_hosts dstdomain api.telegram.org
acl allowed_hosts dstdomain api.github.com
acl allowed_hosts dstdomain discord.com

http_access allow CONNECT allowed_hosts
http_access deny all
```

Adjust the allowlist to match enabled model providers, memory providers, and
messaging platforms.

## Validation

After starting the stack, check that the gateway is running and that only
allowlisted traffic can leave through the proxy.

```bash
docker compose exec --user hermes gateway reformed gateway status

docker compose exec -T gateway bash -s <<'CHECK'
through_proxy() {
  exec 3<>/dev/tcp/egress-proxy/3128 || return
  printf 'CONNECT %s:443 HTTP/1.1\r\nHost: %s:443\r\n\r\n' "$1" "$1" >&3
  timeout 10 head -n 1 <&3
}
echo "Allowed host: $(through_proxy api.openai.com)"
echo "Other host:   $(through_proxy example.com)"
if timeout 5 bash -c '</dev/tcp/1.1.1.1/443' 2>/dev/null; then
  echo "FAIL: the gateway reaches the internet without the proxy"
else
  echo "OK: no direct route"
fi
CHECK
```

The allowed host must answer `200` and the other host `403`. If the allowed host
does not answer `200`, the last line proves nothing, because the computer may be
offline. The image has no `curl`, so a check that calls it always fails.

## Limitations

- DNS resolution can still leak low-value metadata unless you also provide a
  restricted resolver for the internal network.
- This isolates container networking, not the local host terminal backend. For
  stronger command isolation, combine this with a sandboxed execution backend.
- Platform adapters need outbound access to their APIs. Add new adapter hosts to
  the proxy allowlist when enabling those adapters.
- DingTalk, Home Assistant and Mattermost open a WebSocket that does not use the
  proxy, so they cannot connect from this network.
- Docker does not publish ports for a container that joins only an internal
  network, so the host cannot open the API server or webhook ports.

## Related

- [docker-compose.yml](../../docker-compose.yml)
- [Local backends](../local-backends.md)
- [Parity compatibility policy](../parity/compatibility-policy.md)
