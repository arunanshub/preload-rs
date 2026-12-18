#!/bin/bash
# End-to-end: train the real daemon on "node, then chromium", then check whether chromium gets prefetched once node starts.
cd "$(dirname "$0")"; ROUNDS=${ROUNDS:-12}; BIN=${BIN:-../../target/release/preload-rs}; IO=../io
CH=/opt/pw-browsers/chromium-1243/real/chrome-linux64/chrome
node_up() { /opt/node22/bin/node -e "setTimeout(()=>{},$1)" & }
chrome_up() { timeout -s KILL $1 $CH --headless=new --no-sandbox --disable-gpu --user-data-dir=$(mktemp -d /tmp/exp-prof.XXXX) --remote-debugging-port=0 about:blank >/dev/null 2>&1 & }
res() { $IO/cachestat -q < $IO/out/chromium.files | awk '{print $3}' | cut -d= -f2; }
$BIN -c config.toml --no-persist -vv > daemon.log 2>&1 & D=$!
sleep 3
for r in $(seq $ROUNDS); do node_up 9000; sleep 3; chrome_up 5; sleep 7; done
sleep 4; pkill -9 -x chrome; pkill -9 -x chrome_crashpad; sleep 1
sync; echo 3 > /proc/sys/vm/drop_caches; sleep 1
echo "chromium-file residency after drop_caches:            $(( $(res) >> 20 )) MiB"
node_up 9000; sleep 6
echo "chromium-file residency 6s after node started:        $(( $(res) >> 20 )) MiB"
kill $D; wait $D 2>/dev/null
grep "prefetch plan created" daemon.log | tail -3 | sed 's/.*prefetch plan created/plan:/'
grep -c "prefetch failed" daemon.log | sed 's/^/prefetch failures logged: /'
rm -rf /tmp/exp-prof.*
