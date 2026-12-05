-- B23. One purpose per receipt or transaction: Personal, RemixMix, or Cencora.
-- Null means not yet decided. B22 claim_flags stay until this mapping is verified.
-- Not claiming becomes Personal. Any Cencora tick, including a stored Client-X tick,
-- becomes Cencora. RemixMix with no client tick becomes RemixMix.

ALTER TABLE pending_receipt ADD COLUMN purpose TEXT;
ALTER TABLE transactions ADD COLUMN purpose TEXT;

UPDATE pending_receipt
SET purpose = CASE
    WHEN instr(claim_flags, '"Not claiming"') > 0 THEN 'Personal'
    WHEN instr(claim_flags, '"Cencora"') > 0 OR instr(claim_flags, '"Client-X"') > 0 THEN 'Cencora'
    WHEN instr(claim_flags, '"RemixMix"') > 0 THEN 'RemixMix'
    ELSE NULL
END
WHERE claim_flags IS NOT NULL
  AND trim(claim_flags) NOT IN ('', '[]');

UPDATE transactions
SET purpose = CASE
    WHEN instr(claim_flags, '"Not claiming"') > 0 THEN 'Personal'
    WHEN instr(claim_flags, '"Cencora"') > 0 OR instr(claim_flags, '"Client-X"') > 0 THEN 'Cencora'
    WHEN instr(claim_flags, '"RemixMix"') > 0 THEN 'RemixMix'
    ELSE NULL
END
WHERE claim_flags IS NOT NULL
  AND trim(claim_flags) NOT IN ('', '[]');
