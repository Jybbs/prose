values = list(row for row in rows)
unique = set([row for row in rows])
paired = dict((key, value) for key, value in [line.split("=") for line in lines])
