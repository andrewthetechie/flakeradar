// A "real" user gesture is one the browser dispatched itself: synthetic events
// created by script (dispatchEvent) have isTrusted false and never count.
export function isTrustedEvent(event: Event): boolean {
  return event.isTrusted;
}
