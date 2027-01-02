slugify() {
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]' | sed 's/ /-/g'
}
