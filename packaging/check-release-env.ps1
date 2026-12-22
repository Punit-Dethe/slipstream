if ($env:SLIPSTREAM_DEV_PACKAGE -ne "1") {
    $required = @(
        "SLIPSTREAM_GOOGLE_CLIENT_ID",
        "SLIPSTREAM_GOOGLE_CLIENT_SECRET",
        "SLIPSTREAM_HUB_URL",
        "SLIPSTREAM_WAKE_RELAY_URL"
    )
    foreach ($name in $required) {
        if ([string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable($name))) {
            throw "Missing required release variable: $name"
        }
    }
}
