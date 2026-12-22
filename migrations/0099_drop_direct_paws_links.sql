-- Paws archive 1.8.0 only configures signed notifications, and issues are
-- delegated through the Linear app. Drop the direct Paws path: browser link
-- attempts, encrypted personal Paws grants, and the notification origins of
-- issues that path created. Linear handoff origins and webhook events stay.
DROP TABLE paws_notification_origins;
DROP TABLE paws_member_grants;
DROP TABLE paws_link_attempts;
ALTER TABLE dashboard_login DROP COLUMN paws_ticket;
