set -eu
test "$(ls /sys/class/net)" = lo
for port in /dev/virtio-ports/*; do
    test ! -r "$port" && test ! -w "$port"
done
python3 - "$mode" <<'PY'
import json, os, socket, sys, urllib.request

assert not any(key.startswith(('HOOT_', 'SLACK_', 'AWS_', 'GITHUB_')) or key == 'DATABASE_URL' for key in os.environ)
if sys.argv[1] == 'online':
    assert os.environ['BUN_CONFIG_MAX_HTTP_REQUESTS'] == os.environ['npm_config_maxsockets'] == '4'
    assert os.environ['https_proxy'] == os.environ['HTTPS_PROXY'] == 'http://127.0.0.1:18080'
    assert urllib.request.proxy_bypass('localhost')
    with urllib.request.urlopen('https://registry.npmjs.org/cookie/1.1.1', timeout=10) as r:
        assert json.load(r)['version'] == '1.1.1'
    with socket.create_connection(('127.0.0.1', 18080), 5) as proxy:
        proxy.sendall(b'CONNECT blocked.example.test:443 HTTP/1.1\r\nHost: blocked.example.test:443\r\n\r\n')
        assert proxy.makefile('rb').readline().split()[1] == b'403'
else:
    assert 'BUN_CONFIG_MAX_HTTP_REQUESTS' not in os.environ and 'npm_config_maxsockets' not in os.environ
    assert 'HTTPS_PROXY' not in os.environ and 'https_proxy' not in os.environ
    with socket.socket() as s:
        assert s.connect_ex(('127.0.0.1',18080)) != 0
os.environ.clear()
try:
    socket.getaddrinfo('registry.npmjs.org', 443)
except socket.gaierror:
    pass
else:
    raise AssertionError('unexpected guest DNS')
for host in ('192.0.2.1', '2001:db8::1'):
    try:
        socket.create_connection((host, 443), 2)
    except OSError:
        continue
    raise AssertionError('unexpected guest route')
PY
node <<'JS'
const { chromium } = require('/opt/hoot/playwright/node_modules/playwright-core')
const http = require('node:http')
const assert = require('node:assert/strict')
async function test() {
    const browser = await chromium.launch({
        executablePath: '/usr/bin/chromium',
        args: ['--disable-dev-shm-usage']
    })
    const server = http.createServer((_, res) => res.end('guest localhost'))
    try {
        await new Promise(ok => server.listen(0, '127.0.0.1', ok))
        const page = await browser.newPage()
        page.setDefaultTimeout(10000)
        await page.goto('http://127.0.0.1:' + server.address().port)
        assert.equal(await page.textContent('body'), 'guest localhost')
        if (process.env.HTTPS_PROXY) {
            const response = await page.goto('https://registry.npmjs.org/cookie/1.1.1')
            assert.equal(response.status(), 200)
            assert.equal((await response.json()).version, '1.1.1')
        }
    } finally {
        server.close()
        await browser.close()
    }
}
test().catch(e => { console.error(e); process.exitCode = 1 })
JS
