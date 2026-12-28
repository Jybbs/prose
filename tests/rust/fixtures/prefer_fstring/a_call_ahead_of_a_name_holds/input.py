joined = "{} of {}".format(next(steps), total)
padded = "{:>3} of {}".format(next(steps), total)
quoted = "%(step)r of %(total)s" % {"step": next(steps), "total": total}
capped = "{:>3} of {}".format(next(steps), 10)
paired = "{!r} of {:>3}".format(step, total)
