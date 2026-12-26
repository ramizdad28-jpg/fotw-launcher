// Resolve both Windows paths after changing integrity level. This avoids
// flattening paths containing spaces into a command line via the CI helper.
'use strict';
const path = require('node:path');
const local = process.env.LOCALAPPDATA;
process.argv = [
  process.execPath, require.resolve('./windows.cjs'),
  path.join(local,'RAMVERIC Launcher','ramveric-launcher.exe'),
  path.join(process.env.GITHUB_WORKSPACE,'evidence'),
  path.join(local,'Fallen of the Wild Launcher','fotw-launcher.exe')
];
require('./windows.cjs');
