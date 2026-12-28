paired = {key: value for key, value in rows}
copied = dict({key: value for key, value in rows})
yielded = dict((key, value) for key, value in rows)
listed = dict([(key, value) for key, value in rows])
unique = set([(key, value) for key, value in rows])
