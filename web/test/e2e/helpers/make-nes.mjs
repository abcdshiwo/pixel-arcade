import { Buffer } from 'node:buffer'

/**
 * 生成可真实在 NES 模拟器（FCEUmm/Nestopia）运行的自制 NROM 测试游戏字节。
 * - 默认屏幕：纯色（由 index 决定，默认 NES 蓝色 0x02）
 * - 按住 1P A 键：绿色 (0x2A)
 * - 按住 2P A 键：红色 (0x16)
 * - 同时按住 1P A 与 2P A：黄色 (0x28)
 */
export function buildHomebrewNesBytes({ index = 0, defaultColor = 0x02 } = {}) {
  const tableAddr = 0xc100
  const code = [
    0x78,                   // SEI
    0xd8,                   // CLD
    0xa2, 0xff, 0x9a,       // LDX #$FF; TXS
    0x2c, 0x02, 0x20, 0x10, 0xfb, // Wait vblank #1
    0x2c, 0x02, 0x20, 0x10, 0xfb, // Wait vblank #2
    0xa9, 0x0a, 0x8d, 0x01, 0x20, // LDA #$0A; STA $2001 (enable BG rendering)
  ]
  const loopAddr = 0xc000 + code.length
  code.push(
    0x2c, 0x02, 0x20, 0x10, 0xfb, // Wait vblank
    0xa9, 0x01, 0x8d, 0x16, 0x40, // Strobe latch high
    0xa9, 0x00, 0x8d, 0x16, 0x40, // Strobe latch low
    0xad, 0x16, 0x40,             // LDA $4016 (P1 A)
    0x29, 0x01,                   // AND #1
    0xaa,                         // TAX
    0xad, 0x17, 0x40,             // LDA $4017 (P2 A)
    0x29, 0x01,                   // AND #1
    0x0a,                         // ASL A
    0x85, 0x00,                   // STA $00
    0x8a,                         // TXA
    0x05, 0x00,                   // ORA $00
    0xaa,                         // TAX (0=none, 1=P1, 2=P2, 3=both)
    0xbd, tableAddr & 0xff, (tableAddr >> 8) & 0xff, // LDA table,X
    0xaa,                         // TAX
    0xa9, 0x3f, 0x8d, 0x06, 0x20, // PPUADDR = $3F00
    0xa9, 0x00, 0x8d, 0x06, 0x20,
    0x8e, 0x07, 0x20,             // PPUDATA = color
    0xa9, 0x00, 0x8d, 0x06, 0x20, // Reset PPUADDR = $0000
    0x8d, 0x06, 0x20,
    0x4c, loopAddr & 0xff, (loopAddr >> 8) & 0xff, // JMP loop
  )

  const prg = Buffer.alloc(16384, 0xea)
  Buffer.from(code).copy(prg, 0)
  // Palette table at $C100 (offset 0x0100)
  Buffer.from([defaultColor, 0x2a, 0x16, 0x28]).copy(prg, 0x0100)
  // Unique marker so multiple generated ROMs have distinct SHA-256 manifests
  prg.writeUInt32LE(index >>> 0, 0x3000)
  // NMI / RESET / IRQ vectors -> $C000
  for (const vec of [0x3ffa, 0x3ffc, 0x3ffe]) {
    prg.writeUInt16LE(0xc000, vec)
  }

  const header = Buffer.alloc(16)
  header.write('NES\x1a', 'latin1')
  header[4] = 1 // 1 x 16 KiB PRG
  header[5] = 1 // 1 x 8 KiB CHR

  return Buffer.concat([header, prg, Buffer.alloc(8192)])
}
