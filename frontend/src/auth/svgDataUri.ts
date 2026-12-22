// QR codes arrive from the server as SVG documents (`qr_svg`), and the page
// must show them as an img data URI — never as raw HTML, which would let a
// crafted svg run markup past the sanitizer. UTF-8 bytes, base64: btoa alone
// corrupts non-Latin1 characters, so the bytes go through TextEncoder first.

export function svgDataUri(svg: string): string {
  const bytes = new TextEncoder().encode(svg);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return `data:image/svg+xml;base64,${btoa(binary)}`;
}
