# Sourced by the desktop package scripts before they build or stage files.
if [ "${SLIPSTREAM_DEV_PACKAGE:-0}" != 1 ]; then
    missing_value() {
        printf 'Missing required release variable: %s\n' "$1" >&2
        exit 1
    }
    case "${SLIPSTREAM_GOOGLE_CLIENT_ID:-}" in
        *[![:space:]]*) ;; *) missing_value SLIPSTREAM_GOOGLE_CLIENT_ID ;;
    esac
    case "${SLIPSTREAM_GOOGLE_CLIENT_SECRET:-}" in
        *[![:space:]]*) ;; *) missing_value SLIPSTREAM_GOOGLE_CLIENT_SECRET ;;
    esac
    case "${SLIPSTREAM_HUB_URL:-}" in
        *[![:space:]]*) ;; *) missing_value SLIPSTREAM_HUB_URL ;;
    esac
    case "${SLIPSTREAM_WAKE_RELAY_URL:-}" in
        *[![:space:]]*) ;; *) missing_value SLIPSTREAM_WAKE_RELAY_URL ;;
    esac
fi
