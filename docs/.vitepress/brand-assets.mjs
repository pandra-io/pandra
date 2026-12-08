// Render the site's raster assets from the canonical SVGs with librsvg.
import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const asset = (name) => fileURLToPath(new URL(`../public/${name}`, import.meta.url))

execFileSync('rsvg-convert', ['-w', '32', '-h', '32', '-o', asset('favicon.png'), asset('brand/pandra-symbol-mono-light.svg')])
execFileSync('rsvg-convert', ['-b', '#F6F5F2', '-w', '180', '-h', '180', '-o', asset('apple-touch-icon.png'), asset('brand/pandra-symbol-light.svg')])
execFileSync('rsvg-convert', ['-o', asset('og.png'), asset('brand/social-card.svg')])

// An ICO directory with one 32-bit PNG entry, followed by that PNG's bytes.
const png = readFileSync(asset('favicon.png'))
const header = Buffer.alloc(22)
header.writeUInt16LE(1, 2)
header.writeUInt16LE(1, 4)
header[6] = 32
header[7] = 32
header.writeUInt16LE(1, 10)
header.writeUInt16LE(32, 12)
header.writeUInt32LE(png.length, 14)
header.writeUInt32LE(header.length, 18)
writeFileSync(asset('favicon.ico'), Buffer.concat([header, png]))
