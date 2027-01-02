kv_get() {
  key=$1
  default=$2
  shift 2
  for pair in "$@"; do
    case "$pair" in
      "$key"=*) printf '%s\n' "${pair#*=}"; return 0 ;;
    esac
  done
  printf '%s\n' "$default"
}
