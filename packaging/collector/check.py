"""Check the mirror at its own endpoint with its two mounted files. No export is stored."""
import errno
import http.client
import os
import re
import socket
import ssl
import sys
from urllib.parse import urlsplit


def probe(endpoint, ca, token=None):
    if token is not None and os.geteuid() == 0:
        return 15
    if not re.fullmatch(r"https://[a-zA-Z0-9.\[\]:-]+", endpoint):
        return 16
    addr = urlsplit(endpoint)
    try:
        trust = (ssl.create_default_context(cadata=sys.stdin.buffer.read(1 << 20).decode("ascii"))
                 if ca == "-" else ssl.create_default_context(cafile=ca))
    except ssl.SSLError:
        return 11
    headers = {"Content-Type": "text/plain"}
    if token is not None:
        with open(token, "rb") as f:
            key = f.read(1024).strip()
        if not re.fullmatch(b"[a-fA-F0-9]{64}", key):
            return 13
        headers["Authorization"] = "Bearer " + key.decode()
    conn = http.client.HTTPSConnection(addr.hostname, addr.port, timeout=4, context=trust)
    try:
        # The OTLP listener authenticates before checking the media type. A 415
        # proves both steps worked, without reserving a sequence or writing a row.
        conn.request("POST", "/v1/metrics", b"", headers)
        status = conn.getresponse().status
        if token is None:
            return 0 if status == 401 else 16
        return {401: 13, 403: 13, 415: 0}.get(status, 16)
    except ssl.SSLCertVerificationError as error:
        return 12 if error.verify_code in (62, 64) else 17 if error.verify_code in (9, 10) else 11
    except (ConnectionError, socket.gaierror, TimeoutError):
        return 14
    except OSError as error:
        return 14 if error.errno in (errno.ENETUNREACH, errno.EHOSTUNREACH, errno.ENETDOWN, errno.EADDRNOTAVAIL) else 16
    finally:
        conn.close()


MESSAGES = {
    0: "The OTLP listener accepted the collector credential over verified TLS.",
    11: "The collector does not trust the OTLP listener. Mount the installation CA as its CA file and reload.",
    12: "The collector endpoint and certificate name differ. Dial the name supplied to --otlp-name.",
    13: "The collector ingest token is wrong or revoked. Mount the live project token and reload.",
    14: "The collector cannot reach its OTLP listener. Check its address, route and firewall from the collector.",
    15: "The collector files could not be read. Check the mounts and the collector user's permission.",
    16: "The endpoint did not give the expected OTLP response. Check its HTTPS URL and listener port.",
    17: "The listener certificate is outside its validity dates. Check the clock and renew the certificate.",
}


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("Usage: python3 check.py https://HOST:PORT CA_FILE TOKEN_FILE")
    try:
        result = probe(*sys.argv[2:]) if sys.argv[1] == "--listener" else probe(*sys.argv[1:])
    except (FileNotFoundError, PermissionError, IsADirectoryError):
        result = 15
    except (ValueError, OSError, http.client.HTTPException):
        result = 16
    if sys.argv[1] != "--listener":
        print(MESSAGES[result])
    sys.exit(result)
