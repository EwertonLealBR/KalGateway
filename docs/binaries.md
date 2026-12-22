# Install a standalone release

Choose a [release](https://github.com/Kalmantic/KalGateway/releases) with the archive
and checksum for your system. Source archives require compilation. Binary archives
include a console, a loopback configuration and the MIT license.

| Archive suffix | Target |
|---|---|
| linux-x86_64 | 64-bit Intel or AMD, Debian 12 or compatible glibc 2.36+ |
| linux-aarch64 | 64-bit ARM, Debian 12 or compatible glibc 2.36+ |
| darwin-arm64 | Apple Silicon, macOS 15 or later, unsigned build |

On Linux install system CA certificates and the GCC runtime. Verify the checksum before
extracting. For example, from a directory containing both downloaded files on Apple Silicon,
substitute the actual release version in the filename.

```bash
name=kalgateway-v0.2.0-darwin-arm64
shasum -a 256 -c "$name.tar.gz.sha256"
tar -xzf "$name.tar.gz"
cd "$name"
./kalgateway --version
```

Use a private, writable working directory. For a new database only, create credentials
once and save them in a secret manager. Restore them on subsequent launches.

```bash
umask 077
export KALGATEWAY_MASTER_KEY=$(openssl rand -hex 32)
export KALGATEWAY_ADMIN_TOKEN=$(openssl rand -hex 32)
./kalgateway --config kalgateway.yaml
```

Check `curl -fsS http://127.0.0.1:8000/readyz`. Open
[the console](http://127.0.0.1:8001/console/) with the admin token. Keep the
metrics listener private. The example in Playground uses the Docker port, so
change 8080 to 8000 when calling this binary.

Before upgrading, stop the process and back up the complete working directory,
including the database, any WAL files, configuration and usage journal. Keep the
matching master key separately. Replace only the executable, start it and verify
readiness, login and a governed request. To roll back, stop the new process, preserve
the new data for reconciliation, then restore the previous directory and secrets
together. Restoring a snapshot loses later changes. Avoid opening a migrated database
with an older binary.
