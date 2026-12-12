#!/bin/sh
set -eu

if ! command -v apk >/dev/null 2>&1; then
    printf '%s\n' 'Pluto setup requires an Alpine Linux guest with apk.' \
        'If this Lima instance uses another distribution, create a Pluto VM with a new name (Desktop → New VM or pluto/vm/vm create NAME).' \
        'Use the new instance name for future installs and updates.' >&2
    exit 1
fi

apk add --no-progress sudo ca-certificates zip unzip tzdata git curl ripgrep python3 nodejs npm jq sqlite
id pluto-api >/dev/null 2>&1 || adduser -D -H -s /sbin/nologin -h /var/lib/pluto pluto-api
id pluto-tool >/dev/null 2>&1 || adduser -D -H -s /sbin/nologin -h /var/lib/pluto-workspace pluto-tool

install -d -m 0700 -o pluto-api -g pluto-api /var/lib/pluto
install -d -m 0755 -o pluto-tool -g pluto-tool /var/lib/pluto-workspace
cat > pluto.sudoers <<'RULES'
Defaults:pluto-api !use_pty
pluto-api ALL=(pluto-tool) NOPASSWD: NOSETENV: /usr/local/bin/pluto --vm-run-tool *
pluto-api ALL=(pluto-tool) NOPASSWD: NOSETENV: /usr/local/bin/pluto --vm-run-terminal *
pluto-api ALL=(root) NOPASSWD: NOSETENV: /usr/local/libexec/pluto-setup-memory install-runtime
pluto-api ALL=(root) NOPASSWD: NOSETENV: /usr/bin/crontab -u pluto-api -l, /usr/bin/crontab -u pluto-api -
RULES
visudo -cf pluto.sudoers

if [ -x /etc/init.d/pluto-machine ]; then
    rc-service -s pluto-machine stop
    if [ -f /etc/conf.d/pluto-machine ] && [ ! -e /etc/conf.d/pluto ] && [ ! -L /etc/conf.d/pluto ]; then
        cp -p /etc/conf.d/pluto-machine /etc/conf.d/pluto
    fi
    if [ -L /etc/runlevels/default/pluto-machine ]; then
        rc-update del pluto-machine default
    fi
fi
if [ -x /etc/init.d/pluto ]; then
    rc-service -s pluto stop
fi
if [ ! -e /etc/conf.d/pluto ] && [ ! -L /etc/conf.d/pluto ]; then
    install -m 0600 -o root -g root /dev/null /etc/conf.d/pluto
fi
# Replace only the old installer-managed grant so upgrades preserve other rules.
for policy in /etc/sudoers.d/pluto /etc/sudoers.d/pluto-machine; do
    [ -f "$policy" ] || continue
    sed '/^pluto-api ALL=(pluto-tool) NOPASSWD: \/usr\/bin\/env -i \*$/d' "$policy" > pluto-migrated.sudoers
    if ! cmp -s "$policy" pluto-migrated.sudoers; then
        visudo -cf pluto-migrated.sudoers
        install -m 0440 pluto-migrated.sudoers "$policy"
    fi
done
install -d -m 0755 /usr/local/libexec
install -m 0755 setup-memory.sh /usr/local/libexec/pluto-setup-memory
install -m 0440 pluto.sudoers /etc/sudoers.d/pluto-tool
install -m 0755 pluto /usr/local/bin/pluto
install -m 0755 pluto.init /etc/init.d/pluto
sudo -n -u pluto-api /usr/local/bin/pluto --vm-migrate-schedules
if rc-service crond status >/dev/null 2>&1; then
    rc-service crond stop
fi
ln -sfn /usr/share/zoneinfo/Etc/UTC /etc/localtime
printf 'Etc/UTC\n' > /etc/timezone
rc-update add pluto default
rc-service pluto start
rc-update add crond default
rc-service -S crond start
if [ -x /etc/init.d/pluto-machine ]; then
    rm /etc/init.d/pluto-machine
fi
# The next boot can reuse the cached dependency tree from before the rename.
rc-update -u
