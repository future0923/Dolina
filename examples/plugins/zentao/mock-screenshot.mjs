import { deflateSync } from "node:zlib";

const glyphs = {
  7: ["11111","00001","00010","00100","01000","01000","01000"],
  3: ["11111","00001","00001","01111","00001","00001","11111"],
  9: ["11111","10001","10001","11111","00001","00001","11111"],
  1: ["00100","01100","00100","00100","00100","00100","01110"],
};

export function mockScreenshot() {
  const width = 480;
  const height = 200;
  const stride = 1 + width * 3;
  const pixels = Buffer.alloc(height * stride, 249);
  for (let row = 0; row < height; row++) pixels[row * stride] = 0;
  const digits = "7391";
  for (const [index, digit] of [...digits].entries()) {
    for (const [row, line] of glyphs[digit].entries()) {
      for (const [col, pixel] of [...line].entries()) {
        if (pixel !== "1") continue;
        for (let y = 0; y < 15; y++) {
          const start = (48 + row * 15 + y) * stride + 1 + (68 + index * 89 + col * 15) * 3;
          pixels.fill(24, start, start + 45);
        }
      }
    }
  }
  function chunk(name, data) {
    const kind = Buffer.from(name);
    const contents = Buffer.concat([kind, data]);
    let crc = 0xffffffff;
    for (const byte of contents) {
      crc ^= byte;
      for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
    }
    const header = Buffer.alloc(4);
    const tail = Buffer.alloc(4);
    header.writeUInt32BE(data.length);
    tail.writeUInt32BE((crc ^ 0xffffffff) >>> 0);
    return Buffer.concat([header, contents, tail]);
  }
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = 2;
  return Buffer.concat([Buffer.from([137,80,78,71,13,10,26,10]), chunk("IHDR", header),
    chunk("IDAT", deflateSync(pixels)), chunk("IEND", Buffer.alloc(0))]);
}
