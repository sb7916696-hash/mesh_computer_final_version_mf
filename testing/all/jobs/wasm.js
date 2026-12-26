// Builds a small WebAssembly program by hand: a loop that counts down.
const u = (n) => { const o = []; do { let b = n & 127; n >>= 7; o.push(n ? b | 128 : b) } while (n); return o }
const body = [0, 0x03, 0x40, 0x20, 0, 0x42, 1, 0x7d, 0x22, 0, 0x50, 0x45, 0x0d, 0, 0x0b, 0x20, 0, 0x0b]
const section = (id, data) => [id, ...u(data.length), ...data]
const bytes = Uint8Array.from([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, ...section(1, [1, 0x60, 1, 0x7e, 1, 0x7e]), ...section(3, [1, 0]), ...section(7, [1, 3, 0x72, 0x75, 0x6e, 0, 0]), ...section(10, [1, ...u(body.length), ...body])])
require('fs').writeFileSync('out/loop.wasm', bytes)
WebAssembly.instantiate(require('fs').readFileSync('out/loop.wasm')).then(({ instance }) => {
  console.log('left', String(instance.exports.run(20000000000n))); console.log('ran on', require('os').hostname()) })
