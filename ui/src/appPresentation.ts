export function appName(id: string) {
  return id.replace(/[_-]+/g, " ").replace(/\b[a-z]/g, (letter) => letter.toUpperCase());
}

export function appSource(source: string) {
  if (source === "embedded") return "Included with Hoot";
  if (source === "npm") return "npm package";
  if (source === "upload" || source === "Local archive") return "Uploaded package";
  return "External release";
}

export function appState(state: string) {
  if (state === "enabled") return "Enabled";
  if (state === "disabled") return "Disabled";
  if (state === "removed") return "Uninstalled";
  if (state === "pending") return "Awaiting review";
  return "Status unavailable";
}
