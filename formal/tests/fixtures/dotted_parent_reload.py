import importlib
import importlib.abc
from importlib.machinery import ModuleSpec
import json
import sys

prefix="_molt_parent_disappearance"
child=prefix+".leaf"
real=sys.modules
meta=list(sys.meta_path)

class Finder(importlib.abc.MetaPathFinder, importlib.abc.Loader):
    def find_spec(self, name, path=None, target=None):
        if name in (prefix,child):
            events.append(("find",name))
            return ModuleSpec(name,self,is_package=name==prefix)
    def create_module(self,spec):
        return None
    def exec_module(self,module):
        events.append(("exec",module.__name__))

class Registry(dict):
    child_reads=0
    parent_at_second=None
    def get(self,key,*default):
        if key==child:
            self.child_reads+=1
            if self.child_reads==2:
                self.parent_at_second=prefix in self
                if remove and self.parent_at_second:
                    del self[prefix]
                    events.append(("remove",prefix))
        return super().get(key,*default)

for api in ("public_importlib","builtin_fromlist"):
    for remove in (False,True):
        if prefix in real or child in real:
            raise RuntimeError("dotted parent fixture did not start cold")
        events=[]
        registry=Registry(real)
        sys.modules=registry
        sys.meta_path.insert(0,Finder())
        try:
            found=(importlib.import_module(child) if api=="public_importlib"
                   else __import__(child,fromlist=("ignored",)))
            print(json.dumps([api,remove,events,found is sys.modules[child],
                              sys.modules[prefix].leaf is found,registry.parent_at_second],separators=(",",":")))
        finally:
            sys.modules=real
            sys.meta_path[:]=meta
