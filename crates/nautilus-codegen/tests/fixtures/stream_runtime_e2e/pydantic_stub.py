class BaseModel:
    __slots__ = ("__dict__", "__pydantic_fields_set__", "__pydantic_extra__", "__pydantic_private__")

    def __init__(self, **data):
        annotations = {}
        for cls in reversed(type(self).mro()):
            annotations.update(getattr(cls, "__annotations__", {}))
        for name in annotations:
            if name == "nautilus":
                continue
            if name in data:
                value = data[name]
            else:
                value = getattr(type(self), name, None)
            setattr(self, name, value)
        for name, value in data.items():
            setattr(self, name, value)
        object.__setattr__(self, "__pydantic_fields_set__", set(data))

    @property
    def model_fields_set(self):
        return self.__pydantic_fields_set__

    def model_dump(self):
        return dict(self.__dict__)

    @classmethod
    def model_rebuild(cls):
        return cls


def Field(default=None, **_kwargs):
    return default
