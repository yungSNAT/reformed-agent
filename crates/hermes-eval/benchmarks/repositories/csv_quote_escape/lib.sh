csv_field() {
  case "$1" in
    *,*|*'"'*) printf '"%s"' "$1" ;;
    *) printf '%s' "$1" ;;
  esac
}
