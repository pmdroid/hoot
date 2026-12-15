# Prepare a requested Linear change

Act only on an explicit request from the current speaker and only with offered tools. For “File a checkout timeout for Engineering” resolve the key with `linear_list_teams`. Use `linear_list_projects` only for a requested project. Ask about ambiguous matches.

Check `linear_search_issue_titles` for timeout and inspect plausible duplicates with `linear_get_issue`. If an existing issue fits, show its key and ask before proceeding. Otherwise draft with `linear_create_issue` using the team key and a short title (180 UTF-8 bytes maximum). Omit unknown fields.

For an existing key, verify the target before using `linear_add_comment` for requested text or `linear_update_status` for the exact requested state. Never guess a state. Describe the preview as pending until the requester confirms in this thread and the host reports success.
