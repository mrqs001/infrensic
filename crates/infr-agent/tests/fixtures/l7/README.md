# Raw OBI events for the decoder tests

Captured by `lab/tests/l7_fixtures.sh` on 6.12.117+deb13-cloud-amd64 with OBI d23be0d6b709c7e7047067c7e32c2500deee51dd tag-v1.0.0.
Each directory is one traffic class, captured in its own agent run. What every event in a class
must decode to is known from the traffic that was sent:

| Directory | Traffic | Expected |
|---|---|---|
| `http-200` | `GET /call` through front, mid and back | method GET, target /call, status 200 |
| `http-500` | `GET /call` to a server that always fails | method GET, target /call, status 500 |
| `pg-select` | `SELECT v FROM t WHERE id = 1` over TCP, no TLS | method SELECT, status 0 |
| `pg-insert` | `INSERT INTO t VALUES (2, 'two')` | method INSERT, status 0 |
| `pg-error` | `SELECT v FROM no_such_table` | method SELECT, status 1 |

Both ends of every connection were on the capturing host, so each class holds client and server events.
