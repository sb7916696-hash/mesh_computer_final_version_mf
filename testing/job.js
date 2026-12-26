// About 30 seconds of work that says which laptop did it.
const os = require("os");

const end = Date.now() + 30000;
let total = 0;
while (Date.now() < end) {
  for (let i = 0; i < 100000; i++) total += i * i;
}
console.log("This job ran on:", os.hostname());
