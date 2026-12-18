# name|command  (each command must exit by itself)
chrome|/usr/bin/google-chrome --headless=new --no-sandbox --disable-gpu --user-data-dir=/tmp/exp-chrome-profile --dump-dom about:blank
chromium|/opt/pw-browsers/chromium-1243/chrome-linux64/chrome --headless=new --no-sandbox --disable-gpu --user-data-dir=/tmp/exp-chromium-profile --dump-dom about:blank
libreoffice|/usr/bin/libreoffice --headless --convert-to pdf --outdir /tmp/exp-lo /workspace/preload-rs/experiments/io/sample.txt
javac|/usr/bin/javac -d /tmp/exp-java /workspace/preload-rs/experiments/io/Hello.java
node|/opt/node22/bin/node -e "require('http'); require('crypto'); require('zlib'); console.log(1)"
python|/usr/local/bin/python3 -c "import json, asyncio, email, http.client, sqlite3, xml.dom.minidom; print(1)"
