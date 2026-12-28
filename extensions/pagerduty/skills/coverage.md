# PagerDuty coverage

Use pagerduty_list_oncalls at the requested UTC instant or omit at for current coverage. Follow next_offset with the same instant while more is true. Flag incomplete coverage when the result cannot be paged further.

Match the escalation policy ID before naming a responder. Level 1 is primary, higher levels are escalation contacts. Account for overlapping schedules and name all applicable primaries. Distinguish the scheduled responder from the person handling an incident. An unknown end time does not establish the next shift. Never infer a gap from an incomplete page or treat a lookup as a request to page someone.
