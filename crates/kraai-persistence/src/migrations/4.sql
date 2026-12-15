UPDATE records
SET data = replace(replace(replace(data,
    '"kind":"unpin-file"', '"kind":"close-file"'),
    '"kind":"pin-file"', '"kind":"open-file"'),
    '"pinned":', '"opened":')
WHERE kind = 'context' AND typeof(data) = 'text';
