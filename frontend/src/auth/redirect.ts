// The browser's one outward hop of the MCP flow: where the client is sent
// after an approval or a denial. A seam, so tests can watch the assign
// without navigating jsdom.

/** True for the schemes a browser navigates away for; anything else (a private
 *  app scheme, cursor://) hands off to the OS and leaves this page open. */
export function isWebUrl(url: string): boolean {
  try {
    const protocol = new URL(url).protocol;
    return protocol === "https:" || protocol === "http:";
  } catch {
    return false;
  }
}

/** The schemes the page refuses to open, whatever the server answered with —
 *  a second line of defense behind the server's own redirect_uri rules. */
export function isRefusedScheme(url: string): boolean {
  try {
    const protocol = new URL(url).protocol;
    return ["javascript:", "data:", "blob:", "file:"].includes(protocol);
  } catch {
    // Unparseable: nothing safe to open.
    return true;
  }
}

export function assign(url: string): void {
  window.location.assign(url);
}
