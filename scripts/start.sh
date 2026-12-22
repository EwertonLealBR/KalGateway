#!/usr/bin/env bash
# Run from any directory, including via curl | bash. Compatible with macOS Bash 3.
set -euo pipefail

fail() {
  printf 'KalGateway: %s\n' "$*" >&2
  exit 1
}

main() {
  local tool name image volume keys label existing master admin fingerprint
  local proxy control port attempt volumes extra
  for tool in docker openssl curl; do
    command -v "$tool" >/dev/null || fail "Install $tool and try again."
  done
  docker info >/dev/null 2>&1 || fail "Start Docker and check that you can access it."

  name=${KALGATEWAY_NAME:-kalgateway}
  [[ $name =~ ^[a-z0-9][a-z0-9-]+$ ]] || fail "Use a lowercase Docker name with letters, digits or hyphens."
  # Filled with the verified manifest digest in the published launcher.
  local pinned=''
  image=${KALGATEWAY_IMAGE:-$pinned}
  volume="$name-data"
  keys="$HOME/.$name.env"
  label=com.kalmantic.kalgateway.launcher
  proxy=${KALGATEWAY_PROXY_PORT:-8080}
  control=${KALGATEWAY_CONTROL_PORT:-8001}
  for port in "$proxy" "$control"; do
    [[ $port =~ ^[1-9][0-9]{0,4}$ && $port -le 65535 ]] || fail "Invalid port $port."
  done
  [[ $proxy != "$control" ]] || fail "Choose different API and console ports."

  existing=$(docker container ls -a --filter "name=^/${name}$" --format '{{.ID}}')
  if [[ -n $existing ]]; then
    [[ $(docker inspect -f "{{index .Config.Labels \"$label\"}}" "$existing") == 1 ]] ||
      fail "Container $name already exists and was created outside this launcher."
  fi

  # Never generate a replacement key for an existing database.
  volumes=$(docker volume ls --filter "name=^${volume}$" --format '{{.Name}}')
  [[ ! -L $keys ]] || fail "Refusing a credential file symlink at $keys."
  if [[ ! -e $keys ]]; then
    [[ -z $existing && -z $volumes ]] || fail "Restore $keys before using the existing gateway."
    master=$(openssl rand -hex 32)
    admin=$(openssl rand -hex 32)
    (umask 077; set -C; printf 'KALGATEWAY_MASTER_KEY=%s\nKALGATEWAY_ADMIN_TOKEN=%s\n' \
      "$master" "$admin" > "$keys")
  fi
  [[ -f $keys && -O $keys ]] || fail "Expected a credential file owned by you at $keys."
  # Treat the file as data. Never execute its contents or pass arbitrary variables to Docker.
  {
    IFS= read -r master && IFS= read -r admin && ! IFS= read -r extra && [[ -z $extra ]]
  } < "$keys" || fail "Invalid credentials in $keys."
  [[ $master =~ ^KALGATEWAY_MASTER_KEY=[0-9a-f]{64}$ && $admin =~ ^KALGATEWAY_ADMIN_TOKEN=[0-9a-f]{64}$ ]] ||
    fail "Invalid credentials in $keys."
  chmod 600 "$keys"
  fingerprint=$(printf '%s' "$master" | openssl dgst -sha256 -binary | openssl base64 -A)
  if [[ -n $volumes ]]; then
    [[ $(docker volume inspect -f "{{index .Labels \"$label\"}}" "$volume") == "$fingerprint" ]] ||
      fail "Volume $volume is unmanaged or its master key differs. Check $keys."
  fi

  if [[ -n $existing ]]; then
    [[ $(docker inspect -f '{{.State.Running}}' "$existing") == true ]] || docker start "$existing" >/dev/null
  else
    if [[ ${KALGATEWAY_SOURCE:-0} == 1 || -z $image ]]; then
      echo 'Building KalGateway from GitHub. The first build can take several minutes.'
      image="$name:local"
      docker build -t "$image" 'https://github.com/Kalmantic/KalGateway.git#main'
    elif [[ $image == ghcr.io/kalmantic/kalgateway@sha256:* ]]; then
      [[ $image =~ @sha256:[a-f0-9]{64}$ ]] || fail "Invalid image digest."
      docker pull "$image"
    else
      # Local smoke tests can supply a prebuilt image, never an implicit remote tag.
      [[ $image =~ ^kalgateway:[a-z0-9._-]+$ ]] && docker image inspect "$image" >/dev/null ||
        fail "Use a pinned KalGateway digest or a locally built kalgateway image."
    fi
    if [[ -z $volumes ]]; then
      docker volume create --label "$label=$fingerprint" "$volume" >/dev/null
    fi
    (
      export "$master" "$admin"
      docker run -d --name "$name" --restart unless-stopped --label "$label=1" \
        -p "127.0.0.1:$proxy:8000" -p "127.0.0.1:$control:8001" \
        --add-host host.docker.internal:host-gateway \
        -e KALGATEWAY_MASTER_KEY -e KALGATEWAY_ADMIN_TOKEN \
        -v "$volume:/var/lib/kalgateway" "$image" >/dev/null
    )
  fi

  # Report the actual bindings on repeat runs, even if the shell defaults changed.
  proxy=$(docker port "$name" 8000/tcp)
  control=$(docker port "$name" 8001/tcp)
  [[ $proxy == 127.0.0.1:* && $control == 127.0.0.1:* ]] || fail "Check the port bindings for $name."
  for attempt in {1..60}; do
    if curl -qfs --noproxy '*' --max-time 2 "http://$proxy/readyz" >/dev/null &&
       curl -qfs --noproxy '*' --max-time 2 "http://$control/console/" >/dev/null; then
      printf 'KalGateway is ready.\nConsole  http://%s/console/\nAPI      http://%s/v1\n' "$control" "$proxy"
      printf "Show the console login token with\n  sed -n 's/^KALGATEWAY_ADMIN_TOKEN=//p' %q\n" "$keys"
      printf 'Keep %s private and back it up separately from the database.\n' "$keys"
      return
    fi
    sleep 1
  done
  fail "Startup timed out. Check docker logs $name."
}

# A download interrupted before this point cannot start a partial installation.
main "$@" </dev/null
