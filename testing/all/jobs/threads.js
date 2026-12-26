const { Worker, isMainThread, parentPort, workerData } = require('worker_threads')
if (isMainThread) {
  Promise.all([...Array(8).keys()].map((n) => new Promise((ok, no) => new Worker(__filename, { workerData: n }).on('message', ok).on('error', no)))).then((r) => {
    console.log('primes', r.reduce((a, b) => a + b)); console.log('ran on', require('os').hostname()) })
} else { let c = 0; for (let n = workerData * 2e6; n < (workerData + 1) * 2e6; n++) { let p = n > 1; for (let d = 2; d * d <= n; d++) if (n % d === 0) { p = false; break } if (p) c++ } parentPort.postMessage(c) }
