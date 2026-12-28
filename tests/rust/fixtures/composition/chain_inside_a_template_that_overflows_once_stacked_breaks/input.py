rows = query.filter("%s:%s" % (gamma.get(key).strip().lower(), 10000)).order_by(name).all()
