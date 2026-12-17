-- Manual receipt details. Additive only. Live store stays SQLite/libSQL state.db.
-- ocr_text is the original OCR text. A later hand edit must not overwrite it.
-- detail_source is ocr or manual. The existing source column stays the intake channel.

ALTER TABLE pending_receipt ADD COLUMN ocr_text TEXT;
ALTER TABLE pending_receipt ADD COLUMN detail_source TEXT NOT NULL DEFAULT 'ocr';
