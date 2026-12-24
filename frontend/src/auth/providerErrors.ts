// The sentences for a refused provider login. Every known code names the
// reason and who can fix it; an unknown code gets a general sentence, and the
// raw code is never shown.
const PROVIDER_ERRORS = new Map<string, string>([
  ["disabled", "This User is disabled. Ask an admin to enable the User."],
  ["link_unknown", "This link does not name a User. Ask an admin to send you a new link."],
  ["link_expired", "This link has expired. Ask an admin to send you a new link."],
  ["link_used", "This link is already used. Ask an admin to send you a new link."],
  [
    "identity_in_use",
    "This provider identity belongs to another User, or you signed in twice at once. Try again, or ask an admin to check the User and the link.",
  ],
  [
    "unknown_identity",
    "FlakeRadar does not know this provider identity. Ask an admin to create a User and send you a link.",
  ],
  [
    "last_local_admin",
    "This User is the last local admin and cannot become federated. Ask an admin to make another local admin first.",
  ],
  [
    "unknown_groups",
    "The identity provider did not send a groups claim FlakeRadar can use. Ask an operator to check the provider settings, or sign in with your password.",
  ],
  [
    "no_group_match",
    "None of your groups grants access to FlakeRadar. Ask an admin to add your group to the Group mapping.",
  ],
  [
    "username_missing",
    "The identity provider sent no usable username. Ask an operator to check the username claim, or sign in with your password.",
  ],
  ["provider_busy", "Sign-in is busy. Try again in a moment."],
  ["login_expired", "This login started in another tab or browser. Start again."],
  [
    "invalid_request",
    "The identity provider sent an incomplete answer. Start again. If it fails again, ask an operator to check the provider settings.",
  ],
  [
    "provider_failed",
    "FlakeRadar could not accept the identity provider's answer. Ask an operator to check the provider settings.",
  ],
  [
    "provider_unavailable",
    "FlakeRadar could not reach the identity provider. Ask an operator to check the provider connection, or sign in with your password.",
  ],
  [
    "provider_refused",
    "The identity provider refused the sign-in. Ask an operator to check the provider settings, or sign in with your password.",
  ],
  [
    "provider_disabled",
    "Provider login is not configured on this instance. Ask an operator to configure the identity provider, or sign in with your password.",
  ],
]);

export const GENERIC_PROVIDER_ERROR =
  "Provider login did not complete. Start again. If it fails again, ask an operator to check the provider settings.";

/** The sentence for a refused provider login. An unknown code gets a safe
 *  general sentence; the raw code is never shown. */
export function providerErrorMessage(code: string | null): string | null {
  if (code === null || code === "") return null;
  return PROVIDER_ERRORS.get(code) ?? GENERIC_PROVIDER_ERROR;
}
