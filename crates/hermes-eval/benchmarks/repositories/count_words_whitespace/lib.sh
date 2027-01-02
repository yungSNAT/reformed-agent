word_count() {
  spaces=$(printf '%s' "$1" | tr -cd ' ' | wc -c | tr -d ' ')
  printf '%s\n' $((spaces + 1))
}
