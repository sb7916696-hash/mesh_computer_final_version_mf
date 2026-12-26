const s = require('http').createServer((q, r) => r.end('ran on ' + require('os').hostname() + ' at ' + s.address().address)).listen(18793, () => console.log('up'))
