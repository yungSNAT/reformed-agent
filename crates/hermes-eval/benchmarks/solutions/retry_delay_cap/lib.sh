retry_delay() {
  attempt=$1
  cap=${2:-30}
  delay=1
  i=1
  while [ "$i" -lt "$attempt" ]; do
    delay=$((delay * 2))
    i=$((i + 1))
  done
  if [ "$delay" -gt "$cap" ]; then
    delay=$cap
  fi
  printf '%s\n' "$delay"
}
