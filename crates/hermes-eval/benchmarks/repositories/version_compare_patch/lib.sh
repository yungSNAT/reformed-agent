version_gt() {
  awk -v a="$1" -v b="$2" 'BEGIN {
    split(a, x, ".")
    split(b, y, ".")
    if (x[1] + 0 > y[1] + 0) exit 0
    if (x[1] + 0 < y[1] + 0) exit 1
    if (x[2] + 0 > y[2] + 0) exit 0
    exit 1
  }'
}
