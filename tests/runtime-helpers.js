'use strict';

const fs = require('node:fs');

function removeWithRetry(file, force = false) {
  return fs.promises.rm(file, { recursive: true, force, maxRetries: 120, retryDelay: 10 });
}

module.exports = { removeWithRetry };
