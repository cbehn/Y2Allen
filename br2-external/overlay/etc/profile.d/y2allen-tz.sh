if [ -s /data/system/timezone ] && [ -x /usr/sbin/y2-companion ]; then
    Y2_TZ="$(/usr/sbin/y2-companion time-status --posix-tz 2>/dev/null || true)"
    if [ -n "${Y2_TZ}" ]; then
        export TZ="${Y2_TZ}"
    fi
    unset Y2_TZ
fi
