sum_to() {
  n=$1
  i=1
  total=0
  while [ "$i" -le "$n" ]; do
    total=$((total + i))
    i=$((i + 1))
  done
  printf '%s\n' "$total"
}
