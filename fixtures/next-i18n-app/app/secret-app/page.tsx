import { Show } from "../../lib/show";

export const dynamic = "force-dynamic";

export default function SecretApp() {
  return <Show kind="secret-app" value="top-secret" />;
}
