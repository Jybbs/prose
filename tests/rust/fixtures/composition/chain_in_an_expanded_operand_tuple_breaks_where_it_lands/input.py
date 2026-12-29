rows = fetch("%s=%s" % (field.name.strip().lower(), 10000)).order_by(name).all()
