'use strict';
// Loaded by Node when Mesh runs it for another laptop.

// A server there is only ever visited by Mesh, from the same computer. Opened
// to the whole network it would have Windows ask for permission every time.
try {
  const { TCP } = process.binding('tcp_wrap');
  const { bind, bind6 } = TCP.prototype;
  TCP.prototype.bind = function (address, ...rest) {
    return bind.call(this, address === '0.0.0.0' ? '127.0.0.1' : address, ...rest);
  };
  TCP.prototype.bind6 = function (address, port, ...rest) {
    return address === '::' ? bind.call(this, '127.0.0.1', port) : bind6.call(this, address, port, ...rest);
  };
} catch {}

// Asked for a file's real place, Windows names the folder behind the job's
// drive, and build tools then take a project's own files for someone else's.
const fs = require('fs');
const store = /^(\\\\\?\\)?[a-z]:\\programdata\\meshguest\\[^\\]+(?=\\|$)/i;
const drive = process.cwd().slice(0, 2);
const named = (found) => (typeof found === 'string' ? found.replace(store, drive) : found);
const sync = fs.realpathSync.native;
fs.realpathSync.native = (...a) => named(sync(...a));
const later = fs.realpath.native;
fs.realpath.native = (path, options, done = options) =>
  later(path, options === done ? undefined : options, (error, found) => done(error, named(found)));
const promised = fs.promises.realpath;
fs.promises.realpath = async (...a) => named(await promised(...a));
require('module').syncBuiltinESMExports();
