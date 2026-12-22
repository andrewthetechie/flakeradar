// The Account page (issue 430, stories 22-23, 30-32): the password, 2FA,
// sessions and this user's own activity. One column of cards, phone-friendly.
import { ActivitySection } from "./ActivitySection";
import { McpClientsSection } from "./McpClientsSection";
import { ChangePasswordForm } from "./ChangePasswordForm";
import { SessionsSection } from "./SessionsSection";
import { TotpSection } from "./TotpSection";
import { useAuth } from "./AuthContext";

export function AccountPage() {
  const { refresh } = useAuth();
  return (
    <div className="flex flex-col gap-4">
      <h1 className="text-lg font-semibold tracking-tight">Account</h1>
      <section className="rounded-xl border border-line bg-surface px-4 py-4">
        <ChangePasswordForm onSaved={refresh} />
      </section>
      <TotpSection />
      <SessionsSection />
      <McpClientsSection />
      <ActivitySection />
    </div>
  );
}
