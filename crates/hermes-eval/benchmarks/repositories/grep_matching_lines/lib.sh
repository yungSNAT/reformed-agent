matching_lines() {
  grep -c "$1" "$2" || true
}
