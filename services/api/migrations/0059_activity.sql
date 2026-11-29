-- A member's connections card (what they are playing and their profile links),
-- encrypted like their bio, so the server stores ciphertext only.
ALTER TABLE members ADD COLUMN activity_ct BLOB;
