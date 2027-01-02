sum_to() {
  n=$1
  i=0
  total=0
  while [ "$i" -lt "$n" ]; do
    total=$((total + i))
    i=$((i + 1))
  done
  printf '%s\n' "$total"
}
