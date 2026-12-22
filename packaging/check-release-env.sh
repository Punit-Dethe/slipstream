# Sourced by the desktop package scripts before they build or stage files.
if [ "${SLIPSTREAM_DEV_PACKAGE:-0}" != 1 ]; then
    require_value() {
        case "$1" in
            *[![:space:]]*) ;;
            *) printf 'Missing required release variable: %s\n' "$2" >&2; exit 1 ;;
        esac
    }
    require_value "${SLIPSTREAM_GOOGLE_CLIENT_ID:-}" SLIPSTREAM_GOOGLE_CLIENT_ID
    require_value "${SLIPSTREAM_GOOGLE_CLIENT_SECRET:-}" SLIPSTREAM_GOOGLE_CLIENT_SECRET
    require_value "${SLIPSTREAM_HUB_URL:-}" SLIPSTREAM_HUB_URL
    require_value "${SLIPSTREAM_WAKE_RELAY_URL:-}" SLIPSTREAM_WAKE_RELAY_URL
fi
