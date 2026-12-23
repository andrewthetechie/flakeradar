// The Account page (issue 430, stories 22-23, 30-32): the password, 2FA,
// sessions and this user's own activity. One column of cards, phone-friendly.
import { ActivitySection } from "./ActivitySection";
import { McpClientsSection } from "./McpClientsSection";
import { ChangePasswordForm } from "./ChangePasswordForm";
import { SessionsSection } from "./SessionsSection";
import { TotpSection } from "./TotpSection";
import { useAuth } from "./AuthContext";

export function AccountPage() {
  const { me, refresh } = useAuth();
  const federated = me.login_method === "federated";
  return (
    <div className="flex flex-col gap-4">
      <h1 className="text-lg font-semibold tracking-tight">Account</h1>
      {federated ? (
        <section
          className="rounded-xl border border-line bg-surface px-4 py-4"
          aria-label="Sign-in method"
        >
          <h2 className="text-[15px] font-semibold">Sign-in method</h2>
          <p className="mt-1 text-sm text-text-2">
            You are a Federated User. You sign in only through the identity provider.
          </p>
        </section>
      ) : (
        <>
          <section className="rounded-xl border border-line bg-surface px-4 py-4">
            <ChangePasswordForm onSaved={refresh} />
          </section>
          <TotpSection />
        </>
      )}
      <SessionsSection />
      <McpClientsSection />
      <ActivitySection />
    </div>
  );
}
