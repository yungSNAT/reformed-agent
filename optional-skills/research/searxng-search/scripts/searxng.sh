#!/bin/bash
set -euo pipefail
# Usage: ./searxng.sh <query> [max_results] [engines]
# Example: ./searxng.sh "python async" 10 "google,bing"

QUERY="${1:-}"
MAX="${2:-5}"
ENGINES="${3:-google,bing}"

if [ -z "${SEARXNG_URL:-}" ]; then
    echo "Error: SEARXNG_URL is not set"
    exit 1
fi

if [ -z "$QUERY" ]; then
    echo "Usage: $0 <query> [max_results] [engines]"
    exit 1
fi

base_url="$SEARXNG_URL"
while [ "${base_url%/}" != "$base_url" ]; do
    base_url="${base_url%/}"
done

curl -s --fail --max-time 10 --get \
    --data-urlencode "q=${QUERY}" \
    --data-urlencode "format=json" \
    --data-urlencode "limit=${MAX}" \
    --data-urlencode "engines=${ENGINES}" \
    -- "${base_url}/search"
