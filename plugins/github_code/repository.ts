export const api = "https://api.github.com";
export const downloads = "https://codeload.github.com";
export const userRepositories = { route: "/user/repos", namePointer: "/full_name" };
export const repository = {
  origin: api,
  revisionRoute: "/repos/{owner}/{repo}/commits/HEAD",
  revisionAccept: "application/vnd.github.sha",
  archiveRoute: "/repos/{owner}/{repo}/tarball/{revision}",
  redirectOrigin: downloads,
};
