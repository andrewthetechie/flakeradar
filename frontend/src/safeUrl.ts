// Links whose target comes from CI data are rendered only when they are an
// absolute http or https URL (finding F-CIURL). The server rejects other
// schemes for new reports and filters old rows; this is the UI's own guard.
export function safeHttpUrl(url: string | null | undefined): string | null {
  if (!url) return null;
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
    return parsed.href;
  } catch {
    return null;
  }
}
