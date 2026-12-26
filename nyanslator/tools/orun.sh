# orun.sh <out> <words.bin> <mode> <cmd...>: runs the oracle over all words, skipping words that kill the process
out=$1; words=$2; mode=$3; shift 3
n=$(( $(stat -c %s $words) / 4 ))
: > $out
start=0
while [ $start -lt $n ]; do
  "$@" $words $start 99999999 $mode >> $out 2>/dev/null
  done=$(wc -l < $out)
  if [ $done -lt $n ]; then
    printf "%06x DIED\n" $done >> $out
    start=$((done + 1))
  else
    start=$n
  fi
done
