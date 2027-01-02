join_path() {
  left=${1%/}
  right=${2#/}
  if [ -n "$left" ]; then
    printf '%s/%s\n' "$left" "$right"
  else
    printf '%s\n' "$right"
  fi
}
