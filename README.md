# p1api

Reads DSMR 5.0.2 telegrams from a smart meter's P1 port, checks each one's
CRC, stores the readings in Postgres and serves them over a REST API (Axum).
A CLI starts the service as a daemon and stops it again.

## Design

```
 P1 serial port ──► source.rs ──► framer.rs ──► service::process ──► db.rs (Postgres)
 (115200 8N1)       (or --replay)  (split on      CRC16 + parse           │
                                    '/' … '!CRC')  (telegram.rs)          ▼
                                                     │               api.rs (Axum)
                                                     └─► state.rs (latest reading, counters)
```

| Module          | Role |
|-----------------|------|
| `crc.rs`        | CRC16 per spec §6.2: polynomial x¹⁶+x¹⁵+x²+1, LSB first, no XOR in/out (CRC-16/ARC). |
| `telegram.rs`   | Parses a telegram into a typed `Reading`: meter time (S/W → UTC+2/+1), tariffs, power, per-phase V/A/kW, failure log, sags/swells, text message, M-Bus devices (gas, water, heat). Unknown OBIS objects are kept in `objects`. |
| `framer.rs`     | Turns the serial byte stream into complete telegrams; drops partial telegrams and garbage. |
| `source.rs`     | Opens the serial port and reconnects with backoff; `--replay` feeds telegrams from a file instead. |
| `service.rs`    | Validates, parses and stores each telegram; runs the HTTP server; shuts down on SIGTERM/SIGINT. |
| `db.rs`         | Postgres via sqlx. Migrations in `migrations/` run at start. The raw telegram is stored with every reading and is the source of truth. Gas captures are kept once each in `gas_readings`. |
| `api.rs`        | REST endpoints. |
| `daemon.rs`     | `start` (double fork, PID file, log file), `stop` (SIGTERM, wait), `status`. |

## Build and test

```sh
cargo build --release
cargo test
# Include the Postgres end-to-end test:
TEST_DATABASE_URL=postgres://p1api:p1api@localhost/p1api_test cargo test
```

## Run

```sh
export DATABASE_URL=postgres://p1api:secret@localhost/p1api

p1api start                      # daemon, reads /dev/ttyUSB0
p1api status                     # running? plus live counters (exit 3 when stopped)
p1api stop
p1api restart
p1api start --foreground         # for systemd (see contrib/p1api.service) or Docker
p1api migrate                    # apply migrations only
p1api parse capture.txt          # print a captured telegram as JSON

# No meter at hand? Replay the sample telegrams:
p1api --replay tests/telegrams/capture.txt start
```

The user running the service needs read access to the serial device
(usually membership of the `dialout` group).

### Options

Every option can also be set with an environment variable.

| Option | Env | Default |
|---|---|---|
| `--database-url` | `DATABASE_URL` | (required) |
| `--serial-port` | `P1API_SERIAL_PORT` | `/dev/ttyUSB0` |
| `--baud` | `P1API_BAUD` | `115200` |
| `--listen` | `P1API_LISTEN` | `127.0.0.1:8080` |
| `--store-interval-secs` | `P1API_STORE_INTERVAL_SECS` | `0` (store every telegram, one per second) |
| `--pid-file` | `P1API_PID_FILE` | `/tmp/p1api.pid` |
| `--log-file` | `P1API_LOG_FILE` | `/tmp/p1api.log` |
| `--replay` | `P1API_REPLAY` | (off) |
| `--replay-interval-ms` | `P1API_REPLAY_INTERVAL_MS` | `1000` |

Log level: `RUST_LOG` (default `info,sqlx=warn`).

## REST API

| Method | Path | Description |
|---|---|---|
| GET | `/api/v1/health` | `200` when the database answers, `503` otherwise |
| GET | `/api/v1/status` | Uptime, source state, telegram/CRC/parse/store counters, last error |
| GET | `/api/v1/readings/latest` | Most recent valid reading (from memory, else the database) |
| GET | `/api/v1/readings` | Stored readings. `from`, `to` (RFC 3339, by meter time), `limit` (1–10000, default 100), `order` (`asc`/`desc`) |
| GET | `/api/v1/readings/{id}` | One stored reading |
| GET | `/api/v1/readings/{id}/raw` | The telegram exactly as received (text/plain) |
| GET | `/api/v1/mbus` | M-Bus values such as gas: `channel`, `from`, `to` (by capture time), `limit`, `order` |
| GET | `/api/v1/gas` | Gas captures, one per 5 minutes: `channel`, `from`, `to` (by capture time), `limit`, `order` |
| GET | `/api/v1/gas/latest` | Newest capture per gas meter, with `delta_m3` and `flow_m3_per_hour` since the capture before |
| GET | `/api/v1/energy/usage` | Electricity per period from the meter counters: `delivered_kwh`, `returned_kwh`, `net_kwh` and per tariff. Same `bucket`, `tz`, `from`, `to`, `limit`, `order` as `/gas/usage` |
| GET | `/api/v1/gas/usage` | Gas used per period: `bucket` (`hour`, `day` default, `week`, `month`, `year`), `tz` (default `Europe/Amsterdam`), `channel`, `from`, `to`, `limit`, `order` |

Add `objects=true` to reading endpoints to include every raw OBIS object.
Use `Z` or URL-encode `+` in timestamps (`2024-01-01T00:00:00Z`).

Units: energy kWh, power kW, voltage V, current A, gas m³.

```sh
curl localhost:8080/api/v1/readings/latest
curl "localhost:8080/api/v1/readings?from=2024-01-01T00:00:00Z&to=2024-01-02T00:00:00Z&limit=1000"
curl "localhost:8080/api/v1/mbus?channel=1&order=desc&limit=1"
curl localhost:8080/api/v1/gas/latest
curl "localhost:8080/api/v1/gas/usage?bucket=hour&from=2024-01-01T00:00:00Z"
curl "localhost:8080/api/v1/energy/usage?bucket=month&from=2024-01-01T00:00:00Z"
```

### Electricity usage

`/energy/usage` reads the cumulative counters (`1-0:1.8.1`/`1.8.2` delivered,
`1-0:2.8.1`/`2.8.2` returned) of stored readings, by meter time. A period's
usage is its last counter value minus the last value of the period before.
For the first period, the reading just before `from` is the starting point;
without `from`, the first period counts from its own first reading. `from`
and `to` select readings in (from, to]. With `--store-interval-secs`,
usage between two stored readings counts for the period of the later one.

### Gas

A DSMR 5 gas meter (M-Bus device type 3, `0-n:24.1.0`) sends its reading
(`0-n:24.2.1`) every 5 minutes, with the time of capture; the P1 port
repeats that value in every telegram until the next one. p1api stores each
capture once in `gas_readings`, also between full readings when
`--store-interval-secs` is set, so gas history stays complete. Water meters
(device type 7) also report m³ and are not counted as gas.

`/gas/usage` sums the difference between consecutive captures of the same
meter. A capture at 11:00 holds the gas used from 10:55 to 11:00, so it
counts for the 10:00 hour. When captures are missing, the whole gap counts
for the period of the next capture. Values are rounded to the meter's 0.001 m³.

## Notes

* The example telegram in the DSMR 5.0.2 standard (§6.13) prints CRC `EF2F`,
  which does not match the text as printed (the CRC of that text is `E47C`).
  `tests/telegrams/spec_example.txt` carries the computed CRC;
  `spec_example_published_crc.txt` keeps the published one and is expected to fail.
* The other sample telegrams are synthetic, built to the 5.0.2 format with
  correct CRCs. A capture from your own meter (`cat /dev/ttyUSB0 > capture.txt`
  after `stty -F /dev/ttyUSB0 115200 raw`) is worth adding as a test.
