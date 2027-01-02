matching_lines() {
  grep -F -c "$1" "$2" || true
}
