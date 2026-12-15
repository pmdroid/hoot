import type { RegistrationReview } from "./setup";

export function RegistrationDetails({
  review,
  callback,
}: {
  review: RegistrationReview;
  callback?: string;
}) {
  const { registration, scopes, write_scopes } = review;
  return (
    <div className="tight" style={{ overflowWrap: "anywhere" }}>
      <strong>Public OAuth client · S256 PKCE</strong>
      <div>Issuer · {registration.issuer}</div>
      <div>Registration endpoint · {registration.registration_endpoint}</div>
      <div>
        Source · {registration.source === "metadata" ? "Issuer metadata" : "Explicit endpoint"}
      </div>
      <div>Scopes · {scopes.join(", ") || "None"}</div>
      {write_scopes.length > 0 && <div>Additional write scopes · {write_scopes.join(", ")}</div>}
      <div>Callback URL · {callback ?? "Unavailable"}</div>
    </div>
  );
}
