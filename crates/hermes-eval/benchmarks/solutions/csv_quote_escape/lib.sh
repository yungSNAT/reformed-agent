csv_field() {
  case "$1" in
    *,*|*'"'*)
      escaped=$(printf '%s' "$1" | sed 's/"/""/g')
      printf '"%s"' "$escaped"
      ;;
    *) printf '%s' "$1" ;;
  esac
}
