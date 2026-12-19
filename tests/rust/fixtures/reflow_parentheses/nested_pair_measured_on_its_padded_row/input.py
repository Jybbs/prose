def step(alpha, beta):
    first = alpha
    second_name = beta
    value = (
        (
          ((alpha or gamma_value_name) or (0 or alpha))
        ).run(item.name,
                k1=("text" or (0)))
    )
    return value
