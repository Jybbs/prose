drawn = {key: value for key, value in ((row, next(steps)) for row in rows)}
kept = {key: value for key, value in ((row, row) for row in rows if next(steps))}
called = dict((row, next(steps)) for row in rows)
listed = list((row, next(steps)) for row in rows)
read = {key: value for key, value in ((row.key, row.width) for row in rows)}
