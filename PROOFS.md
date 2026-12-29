# Theorem statements

These statements are copied verbatim from the `model` block in `src/compiler.rs`: all
sixty-five counted boundary statements (twenty-seven independent property statements and
thirty-eight restated conditions), together with the existential acceptance form and the ten
supporting lemmas invoked directly by `#assay` in `audit/Audit/`. Definitions
and proof terms in `src/compiler.rs` are authoritative. The properties apply to all Lean schemas,
sessions and selections. A successful resolution is required where stated. The scope is
the compiler in `rusuna`. PostgreSQL execution and subscription polling in
`rusuna_server::postgres` are covered by Rust tests.

## Independent properties

Fifteen properties, expressed by twenty-seven boundary statements. `resolve_tables` is a
consequence of the scan condition property, not an additional independent property.
`resolve_permissions`, the intermediate traversal lemmas and the pre-permission
`resolveSelection` lemmas support these same properties.

```lean
theorem run_params (schema : Schema) (session : Session) (root : Selection) :
    match run schema session root with
    | .ok compiled => compiled.params = documentValues schema session root
    | .error _ => True
```

```lean
theorem compile_params (query : Query) : (compile query).params = queryValues query
```

```lean
theorem resolve_values (schema : Schema) (session : Session) (root : Selection) :
    match resolve schema session root with
    | .ok query => queryValues query = documentValues schema session root
    | .error _ => True
```

```lean
theorem compile_erase (query : Query) : (compile (eraseQuery query)).sql = (compile query).sql
```

```lean
theorem placeholders_numbered (query : Query) :
    placeholders query = List.range' 1 (queryValues query).length
```

```lean
theorem slots_numbered (toks : List Tok) :
    slots toks = List.range' 1 (render toks).params.length
```

```lean
theorem unquote_quote (name rest : List Char) (h : rest.head? ≠ some '"') :
    unquoteChars (quoteChars name ++ rest) = some (name, rest)
```

```lean
theorem unquote_quoteChars (name : List Char) : unquoteChars (quoteChars name) = some (name, [])
```

```lean
theorem unquote_quoteString (name rest : List Char) (h : rest.head? ≠ some '\'') :
    unquoteStringChars (quoteStringChars name ++ rest) = some (name, rest)
```

```lean
theorem unquote_quoteStringChars (name : List Char) : unquoteStringChars (quoteStringChars name) = some (name, [])
```

```lean
theorem resolve_declared (schema : Schema) (session : Session) (root : Selection)
    (query : Query) (h : resolve schema session root = .ok query) :
    ∀ scan ∈ allScans query, ∃ table ∈ schema.tables, table.name = scan.name ∧
      ∃ body ∈ tableBodies schema table,
        ((body = .relation ∧ scan.source = .table table.schema table.table) ∨
          (body ≠ .relation ∧ (sourceToks scan.source).map eraseTok = templateToks body))
```

`tableBodies` is the body of the type and the function bodies of the root fields that return
it:

```lean
def tableBodies (schema : Schema) (table : Table) : List Body :=
  table.body :: schema.roots.filterMap fun root => if root.target = table.name then root.body else none
```

`templateToks` is the declared statement of a native query with each `{{name}}` as a
placeholder, or the declared call of a function with a placeholder for each argument:

```lean
def partShape : Part → Tok
  | .text sql => .lex (.raw sql)
  | .arg _ => .param (.int 0)

def templateToks : Body → List Tok
  | .relation => []
  | .statement parts _ => lift [.raw "("] ++ parts.map partShape ++ lift [.raw ")"]
  | .function schema name parameters => callToks schema name (parameters.map fun p => (p, .int 0))
```

For a table, the conclusion is the one of a scan of the declared SQL table. For a native
query or a function, the scan's SQL text equals the declared statement or call and only
parameters differ.

```lean
theorem distinct_iff (aliases : List String) : distinct aliases = true ↔ aliases.Nodup
```

```lean
theorem resolve_scan_conditions (schema : Schema) (session : Session) (root : Selection)
    (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
    ∀ scan ∈ allScans query, ∃ condition,
      roleCondition schema session scan.name = .ok condition ∧
      (scan.conds = condition ∨ ∃ es, scan.conds = .and es ∧ condition ∈ es)
```

```lean
theorem resolve_columns (schema : Schema) (session : Session) (root : Selection)
    (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
    ∀ read ∈ queryReads query, ∃ table ∈ schema.tables, table.name = read.1 ∧
      ∃ permission ∈ schema.permissions, permission.role = session.role ∧ permission.target = read.1 ∧
        ∃ field ∈ table.columns, field.field ∈ permission.columns ∧ field.column = read.2
```

```lean
theorem resolve_tables (schema : Schema) (session : Session) (root : Selection)
    (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
    ∀ scan ∈ allScans query, ∃ permission ∈ schema.permissions,
      permission.role = session.role ∧ permission.target = scan.name
```

```lean
theorem resolveOrder_error (table : Table) (order : List Order) :
    match resolveOrder table order with
    | .ok _ => True
    | .error e =>
      ((order.find? fun o => (findColumn table o.field).isNone).map
        fun o => Error.unknownField table.name o.field) = some e
```

The row limit property concerns the sites Hasura v2.51.6 bounds by a select permission's
`limit`. `queryLimits` lists them with the scan or `nodes` limit the plan carries: the scan of
a list root, the scan of each array relationship, and the `nodes` field of an aggregate root or
an aggregate relationship, at every depth of the selection tree. Object relationships, the
by-primary-key root (kind `object`), aggregate rows and the scans of relationship predicates
(`EXISTS`) are not sites: Hasura does not bound them.

```lean
def listLimits (kind : Kind) (scan : Scan) (children : List Node) : List (String × Option Nat) :=
  match kind with
  | .object => []
  | .array => [(scan.name, scan.limit)]
  | .aggregate => children.filterMap fun n => (nodesLimit n).map fun l => (scan.name, l)

mutual
def nodeLimits : Node → List (String × Option Nat)
  | .column _ _ => []
  | .group _ ns | .nodes _ _ _ ns => nodesLimits ns
  | .relation _ kind scan _ _ ns => listLimits kind scan ns ++ nodesLimits ns
def nodesLimits : List Node → List (String × Option Nat)
  | [] => []
  | n :: ns => nodeLimits n ++ nodesLimits ns
end

def queryLimits (query : Query) : List (String × Option Nat) :=
  listLimits query.kind query.scan query.children ++ nodesLimits query.children
```

```lean
theorem resolve_limits (schema : Schema) (session : Session) (root : Selection)
    (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
    ∀ site ∈ queryLimits query, ∀ permission, findPermission schema session.role site.1 = some permission →
      ∀ cap, permission.limit = some cap → ∃ n, site.2 = some n ∧ n ≤ cap
```

`capLimit` computes the limit of a site from the permission's `limit` and the query's. Together,
the three statements below make it the smaller of the two when both are present.

```lean
theorem capLimit_cap (cap limit : Option Nat) :
    ∀ c, cap = some c → ∃ n, capLimit cap limit = some n ∧ n ≤ c
```

```lean
theorem capLimit_user (cap limit : Option Nat) :
    ∀ l, limit = some l → ∃ n, capLimit cap limit = some n ∧ n ≤ l
```

```lean
theorem capLimit_choice (cap limit : Option Nat) :
    capLimit cap limit = limit ∨ capLimit cap limit = cap
```

The write properties concern post-write checks that abort the statement, row conditions
on updates and deletes, and writable columns including the separation of user inputs
from presets. The table-permission witness is a consequence of the same guarantee.
`resolveWrite_returning_conditions` extends the existing read-scan property to mutation
outputs; it is not a separate kind of authorization property.

```lean
theorem resolveWrite_permissions (schema : Schema) (catalog : WriteCatalog) (session : Session)
    (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
    (role : session.role ≠ "admin") :
    ∃ permission, findWritePermission catalog session.role plan.target plan.kind = some permission ∧
      ∃ condition check, writePolicy schema session permission = .ok (condition, check) ∧
        (plan.kind = .insert ∨ plan.conds = condition ∨ ∃ es, plan.conds = .and es ∧ condition ∈ es) ∧
        (plan.kind = .delete ∨ plan.check = .abort check) ∧
        (∀ assignment ∈ writeColumns plan, writeColumnAllowed schema permission assignment = true)
```

```lean
theorem resolveWrite_user_columns (schema : Schema) (catalog : WriteCatalog) (session : Session)
    (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
    (role : session.role ≠ "admin") :
    ∃ permission, findWritePermission catalog session.role input.target input.kind = some permission ∧
      ∀ value ∈ input.objects.flatten ++ input.sets ++ input.increments,
        value.1 ∈ permission.columns ∧ value.1 ∉ permission.presets.map (·.1)
```

```lean
theorem resolveWrite_tables (schema : Schema) (catalog : WriteCatalog) (session : Session)
    (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
    (role : session.role ≠ "admin") :
    ∃ permission ∈ catalog.permissions, permission.role = session.role ∧
      permission.target = plan.target ∧ permission.kind = plan.kind
```

```lean
theorem resolveWrite_returning_conditions (schema : Schema) (catalog : WriteCatalog) (session : Session)
    (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
    (role : session.role ≠ "admin") (alias : String) (nodes : List Node)
    (output : WriteOutput.rows alias nodes ∈ plan.outputs) :
    ∀ scan ∈ (nodesScans nodes).flatMap scanTree, ∃ condition,
      roleCondition schema session scan.name = .ok condition ∧
      (scan.conds = condition ∨ ∃ es, scan.conds = .and es ∧ condition ∈ es)
```

```lean
theorem resolveWrite_declared (schema : Schema) (catalog : WriteCatalog) (session : Session)
    (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan) :
    ∃ table ∈ schema.tables, table.name = plan.target ∧ table.schema = plan.schema ∧ table.table = plan.table
```

The parameters of a write statement are the values of its plan in the order of the SQL text.

```lean
theorem emitWrite_params (plan : WritePlan) : (render (emitWrite plan)).params = writeValues plan
```

```lean
theorem runWrite_params (schema : Schema) (catalog : WriteCatalog) (session : Session) (input : WriteInput) :
    (runWrite schema catalog session input).toOption.map (fun entry => entry.params) =
      (resolveWrite schema catalog session input).toOption.map writeValues
```

```lean
def writeCheckValues : WriteCheck → List Value
  | .unchecked => []
  | .abort condition => predicateValues condition

def assignmentValues (assignment : Assignment) : List Value :=
  if assignment.excluded then [] else [assignment.value]

def conflictValues (conflict : ConflictPlan) : List Value :=
  if conflict.assignments.isEmpty then [] else conflict.assignments.flatMap assignmentValues ++ predicateValues conflict.conds

def checkValues (plan : WritePlan) : List Value :=
  writeCheckValues plan.check ++ match plan.conflict with
    | none => []
    | some conflict => if conflict.assignments.isEmpty then [] else writeCheckValues conflict.check

def rowValues (columns : List String) (row : List Assignment) : List Value :=
  columns.flatMap fun c => ((row.find? (fun entry => entry.column == c)).map (fun entry => entry.value)).toList

def writeBodyValues (plan : WritePlan) : List Value :=
  match plan.kind with
  | .insert => if plan.objects.isEmpty then [] else
    plan.objects.flatMap (rowValues (plan.objects.flatten.map (fun entry => entry.column)).eraseDups) ++
      plan.conflict.toList.flatMap conflictValues ++ checkValues plan
  | .update => if plan.assignments.isEmpty then [] else
    plan.assignments.flatMap assignmentValues ++ predicateValues plan.conds ++ checkValues plan
  | .delete => predicateValues plan.conds ++ checkValues plan

def writeOutputValues (target : String) : WriteOutput → List Value
  | .count _ => []
  | .rows _ children => nodesValues (snapshotNodes target children)

def writeValues (plan : WritePlan) : List Value :=
  writeBodyValues plan ++ plan.outputs.flatMap (writeOutputValues plan.target)
```

## Conditions restated next to their implementations

Thirty-eight boundary statements. The selection acceptance equalities compare success
with a separate Boolean traversal. Their seven expression, ordering, scan and node
lemmas and the existential success form below support the same conditions and are
not counted again.

```lean
theorem aliasValid_iff (alias : String) :
    aliasValid alias = true ↔ alias ≠ "" ∧ alias ≠ rowAlias ∧ alias.utf8ByteSize ≤ 63
```

```lean
theorem selectionValid_iff (aliases : List String) :
    selectionValid aliases = true ↔
      aliases ≠ [] ∧ aliases.length ≤ maxFields ∧ (∀ a, a ∈ aliases → aliasValid a = true)
        ∧ aliases.Nodup
```

```lean
theorem relationValid_iff (relation : Relation) :
    relationValid relation = true ↔
      relation.parent ≠ [] ∧ relation.parent.length = relation.child.length
```

```lean
theorem lateralScan_object (scan : Scan) :
    lateralScan .object scan = ⟨scan.name, scan.source, scan.conds, [], some 1, none⟩
```

```lean
theorem lateralScan_array (scan : Scan) : lateralScan .array scan = scan
```

```lean
theorem lateralScan_aggregate (scan : Scan) : lateralScan .aggregate scan = scan
```

```lean
theorem lateralScan_limit (kind : Kind) (scan : Scan) :
    (lateralScan kind scan).limit = (if kind = .object then some 1 else scan.limit)
```

```lean
theorem scalarValid_iff (v : Value) : scalarValid v = true ↔
    (v != .null && (match v with
      | .float bits => (bits / 4503599627370496) % 2048 != 2047
      | _ => true)) = true
```

```lean
theorem membershipValid_iff (vs : List Value) : membershipValid vs = true ↔
    vs.length ≤ maxInValues ∧ ∀ v ∈ vs, scalarValid v = true
```

```lean
theorem predicateEq_iff (e f : Predicate) : predicateEq e f = true ↔ e = f
```

```lean
theorem predicatesEq_iff (es fs : List Predicate) : predicatesEq es fs = true ↔ es = fs
```

```lean
theorem hasConjunct_iff (condition expression : Predicate) :
    hasConjunct condition expression = true ↔
      expression = condition ∨ ∃ es, expression = .and es ∧ condition ∈ es
```

```lean
theorem addPermission_condition (schema : Schema) (session : Session) (scan : Scan) :
    addPermission schema session scan = (roleCondition schema session scan.name).map
      (fun condition => .mk scan.name scan.source (.and [scan.conds, condition]) scan.order scan.limit scan.offset)
```

```lean
theorem appendCondition_exact (scan : Scan) (condition : Predicate) :
    appendCondition scan condition =
      .mk scan.name scan.source (.and [scan.conds, condition]) scan.order scan.limit scan.offset
```

```lean
theorem limitScan_exact (cap : Option Nat) (scan : Scan) :
    limitScan cap scan = .mk scan.name scan.source scan.conds scan.order (capLimit cap scan.limit) scan.offset
```

```lean
theorem listScan_array (cap : Option Nat) (scan : Scan) : listScan .array cap scan = limitScan cap scan
```

```lean
theorem listScan_other (kind : Kind) (cap : Option Nat) (scan : Scan) (h : kind ≠ .array) :
    listScan kind cap scan = scan
```

```lean
theorem limitNodes_limit (cap : Option Nat) (node : Node) :
    nodesLimit (limitNodes cap node) = (nodesLimit node).map (capLimit cap)
```

```lean
theorem listChildren_limits (cap : Option Nat) (children : List Node) :
    (listChildren .aggregate cap children).map nodesLimit = children.map fun n => (nodesLimit n).map (capLimit cap)
```

```lean
theorem listChildren_other (kind : Kind) (cap : Option Nat) (children : List Node) (h : kind ≠ .aggregate) :
    listChildren kind cap children = children
```

```lean
theorem sourceToks_table (schema table : String) : sourceToks (.table schema table) = [.lex (sourceLex schema table)]
```

```lean
theorem sourceToks_tokens (toks : List Tok) : sourceToks (.tokens toks) = toks
```

```lean
theorem sourceFits_iff (table : Table) (body : Body) (source : Source) :
    sourceFits table body source = true ↔
      (body = .relation ∧ source = .table table.schema table.table) ∨
        (body ≠ .relation ∧ (sourceToks source).map eraseTok = templateToks body)
```

```lean
theorem sourceDeclared_iff (schema : Schema) (table : Table) (source : Source) :
    sourceDeclared schema table source = true ↔
      ∃ body ∈ tableBodies schema table, sourceFits table body source = true
```

```lean
theorem tableBodies_iff (schema : Schema) (table : Table) (body : Body) :
    body ∈ tableBodies schema table ↔
      body = table.body ∨ ∃ root ∈ schema.roots, root.target = table.name ∧ root.body = some body
```

```lean
theorem namedToks_pair (name : String) (value : Value) (next : String × Value) (rest : List (String × Value)) :
    namedToks ((name, value) :: next :: rest) =
      [.lex (.ident name), .lex (.raw "=>"), .param value, .lex (.raw ",")] ++ namedToks (next :: rest)
```

```lean
theorem namedToks_single (name : String) (value : Value) :
    namedToks [(name, value)] = [.lex (.ident name), .lex (.raw "=>"), .param value]
```

```lean
theorem callToks_exact (schema name : String) (arguments : List (String × Value)) :
    callToks schema name arguments = lift [sourceLex schema name, .raw "("] ++ namedToks arguments ++ lift [.raw ")"]
```

```lean
theorem argumentValid_iff (v : Value) : argumentValid v = true ↔ v = .null ∨ scalarValid v = true
```

```lean
theorem acceptsArguments_iff (body : Body) (arguments : List (String × Value)) :
    acceptsArguments body arguments = true ↔
      bodyValid body = true ∧ arguments.map (·.1) = bodyParameters body ∧
        ∀ argument ∈ arguments, argumentValid argument.2 = true
```

```lean
theorem resolveSource_exact (table : Table) (body : Body) (arguments : List (String × Value)) :
    resolveSource table body arguments =
      if acceptsArguments body arguments then .ok (bodySource table arguments body)
      else .error (.invalidArguments table.name)
```

```lean
theorem resolveSelection_accepts (schema : Schema) (root : Selection) :
    (resolveSelection schema root).isOk = acceptsSelection schema root
```

```lean
theorem runSelection_accepts (schema : Schema) (root : Selection) :
    (runSelection schema root).isOk = acceptsSelection schema root
```

Acceptance for a role, with the specification it uses:

```lean
theorem resolve_accepts (schema : Schema) (session : Session) (root : Selection) :
    (resolve schema session root).isOk =
      yields (resolveSelection (visibleSchema schema session.role) root) (queryAuthorized schema session)
```

```lean
theorem run_accepts (schema : Schema) (session : Session) (root : Selection) :
    (run schema session root).isOk =
      yields (resolveSelection (visibleSchema schema session.role) root) (queryAuthorized schema session)
```

```lean
def yields (result : Except Error α) (accepted : α → Bool) : Bool :=
  match result with
  | .ok value => accepted value
  | .error _ => false

def scanAuthorized (schema : Schema) (session : Session) (scan : Scan) : Bool :=
  (findTable schema scan.name).any (fun table => sourceDeclared schema table scan.source) &&
    match roleCondition schema session scan.name with
    | .error _ => false
    | .ok condition => (predicateScans condition).all (scanPermitted schema session)

def queryAuthorized (schema : Schema) (session : Session) (query : Query) : Bool :=
  if session.role == "admin" then queryPermitted schema session query else
  (allScans query).all (scanAuthorized schema session) &&
    (scanColumns query.scan ++ nodesColumns query.scan.name query.children).all
      (fun c => columnPermitted schema session c.1 c.2)
```

```lean
theorem applyWriteCondition_exact (kind : WriteKind) (user condition : Predicate) :
    applyWriteCondition kind user condition = (if kind = .insert then user else .and [user, condition])
```

```lean
theorem applyWriteCheck_exact (kind : WriteKind) (check : Predicate) :
    applyWriteCheck kind check = (if kind = .delete then .unchecked else .abort check)
```

```lean
theorem applyWritePermission_conditions (plan : WritePlan) (condition check : Predicate) :
    (applyWritePermission plan condition check).conds = (if plan.kind = .insert then plan.conds else .and [plan.conds, condition]) ∧
    (applyWritePermission plan condition check).check = (if plan.kind = .delete then .unchecked else .abort check)
```

## Checks of individual values

None. Unit tests and fixtures are not counted as theorems.

## Selection acceptance

This checker describes pre-permission resolution. It shares pure name and mode
lookups and the verified scalar, membership, alias, relationship and argument checks with
the resolver. It calls no resolver or exception-returning helper and constructs no
`Query`, `Node` or `Scan`. Child aliases are checked by their containing selection.

```lean
mutual
def acceptsExpression (schema : Schema) (table : Table) (depth : Nat)
    (e : Expression String Value) : Bool :=
  depth ≤ maxFilterDepth && match e with
  | .compare field _ value => (findColumn table field).isSome && scalarValid value
  | .member field _ values => (findColumn table field).isSome && membershipValid values
  | .isNull field _ => (findColumn table field).isSome
  | .and es | .or es => es.length ≤ maxFields && acceptsExpressions schema table (depth + 1) es
  | .not e => acceptsExpression schema table (depth + 1) e
  | .relation name e => match findRelation table name with
    | none => false
    | some relation => decide (relation.kind ≠ .aggregate) && relationValid relation &&
      match findTable schema relation.target with
      | none => false
      | some target => acceptsArguments target.body [] && acceptsExpression schema target (depth + 1) e
termination_by sizeOf e
def acceptsExpressions (schema : Schema) (table : Table) (depth : Nat)
    (es : List (Expression String Value)) : Bool :=
  match es with
  | [] => true
  | e :: es => acceptsExpression schema table depth e && acceptsExpressions schema table depth es
termination_by sizeOf es
end

def acceptsFilter (schema : Schema) (table : Table) (conds : Option (Expression String Value)) : Bool :=
  conds.all (acceptsExpression schema table 0)

def acceptsOrder (table : Table) (order : List Order) : Bool :=
  order.all fun o => (findColumn table o.field).isSome

def acceptsScan (schema : Schema) (table : Table) (body : Body) (arguments : List (String × Value))
    (conds : Option (Expression String Value)) (order : List Order) : Bool :=
  acceptsArguments body arguments && acceptsFilter schema table conds && acceptsOrder table order

mutual
def acceptsNode (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
    (selection : Selection) : Bool :=
  let arguments := selection.conds.isNone && selection.order.isEmpty &&
    selection.limit.isNone && selection.offset.isNone
  selection.arguments.isEmpty && match modeLeaf table mode selection.name with
  | some _ => arguments && selection.children.isEmpty
  | none => match childMode mode selection.name with
    | some next => depth < maxDepth + 3 && arguments &&
      selectionValid (selection.children.map (·.alias)) &&
      acceptsNodes schema table (depth + 1) next selection.children
    | none => decide (mode = .row) && match findRelation table selection.name with
      | none => false
      | some relation => match findTable schema relation.target with
        | none => false
        | some target => depth < maxDepth && (decide (relation.kind ≠ .object) || arguments) &&
          relationValid relation && selectionValid (selection.children.map (·.alias)) &&
          acceptsScan schema target target.body [] selection.conds selection.order &&
          acceptsNodes schema target (depth + 1) (relationMode relation.kind) selection.children
termination_by sizeOf selection
decreasing_by all_goals cases selection <;> simp_all <;> omega
def acceptsNodes (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
    (selections : List Selection) : Bool :=
  match selections with
  | [] => true
  | selection :: selections =>
    acceptsNode schema table depth mode selection && acceptsNodes schema table depth mode selections
termination_by sizeOf selections
end

def acceptsSelection (schema : Schema) (root : Selection) : Bool :=
  match schema.roots.find? (·.field = root.name) with
  | none => false
  | some field => match findTable schema field.target with
    | none => false
    | some table => selectionValid (root.children.map (·.alias)) &&
      acceptsScan schema table (field.body.getD table.body) root.arguments root.conds root.order &&
      acceptsNodes schema table 0 (if field.kind = .aggregate then .aggregate else .row) root.children
```

The success statement also has an existential form:

```lean
theorem resolveSelection_ok_iff (schema : Schema) (root : Selection) :
    (∃ query, resolveSelection schema root = .ok query) ↔ acceptsSelection schema root = true
```

`audit/Audit/Acceptance.lean` also invokes the following ten supporting lemmas directly
in `#assay` (not counted separately from the sixty-five boundary statements above):

```lean
theorem bodySource_values (table : Table) (arguments : List (String × Value)) (body : Body) :
    sourceValues (bodySource table arguments body) = argumentValues arguments body
```

```lean
theorem bodySource_fits (table : Table) (arguments : List (String × Value)) (body : Body) :
    sourceFits table body (bodySource table arguments body) = true
```

```lean
theorem resolveSelection_kind (schema : Schema) (root : Selection) :
    match resolveSelection schema root with
    | .ok query =>
      ∃ field, schema.roots.find? (fun f => f.field = root.name) = some field ∧
        query.kind = match field.kind with
          | .list => Kind.array
          | .aggregate => Kind.aggregate
          | .single => Kind.object
    | .error _ => True
```

```lean
theorem resolveSelection_values (schema : Schema) (root : Selection) :
    match resolveSelection schema root with
    | .ok query => queryValues query = rootValues schema root ++ selectionValues root
    | .error _ => True
```

```lean
theorem runSelection_params (schema : Schema) (root : Selection) :
    match runSelection schema root with
    | .ok compiled => compiled.params = rootValues schema root ++ selectionValues root
    | .error _ => True
```

```lean
theorem resolveExpressions_accepts (schema : Schema) (table : Table) (depth : Nat)
    (es : List (Expression String Value)) :
    (resolveExpressions schema table depth es).isOk = acceptsExpressions schema table depth es
```

```lean
theorem resolveFilter_accepts (schema : Schema) (table : Table) (conds : Option (Expression String Value)) :
    (resolveFilter schema table conds).isOk = acceptsFilter schema table conds
```

```lean
theorem resolveOrder_accepts (table : Table) (order : List Order) :
    (resolveOrder table order).isOk = acceptsOrder table order
```

```lean
theorem resolveScan_accepts (schema : Schema) (table : Table) (body : Body) (arguments : List (String × Value))
    (conds : Option (Expression String Value)) (order : List Order) (limit offset : Option Nat) :
    (resolveScan schema table body arguments conds order limit offset).isOk =
      acceptsScan schema table body arguments conds order
```

```lean
theorem resolveNodes_accepts (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
    (scanOrder : List (String × Direction)) (selections : List Selection) :
    (resolveNodes schema table depth mode scanOrder selections).isOk =
      acceptsNodes schema table depth mode selections
```

## Boundary

Rust handles role visibility, template rendering, HTTP execution, and response validation for REST and SOAP data sources. SOAP projects XML to JSON for the shared HTTP data-source runtime. Rust writes RPC literal and encoded requests, expands encoded references within node, depth, and byte budgets, and reconstructs MTOM responses within the HTTP body limit. The WSDL 1.1 importer generates SDL for document/literal, rpc/literal, and rpc/encoded bindings. Local HTTP tests check both SOAP versions, reference and array projection, MIME faults and size limits, and execution through generated SDL. Rust also renders fixed SOAP headers, generates WS-Security and WS-Addressing values per HTTP attempt, and projects response header text. The request keys use stable inputs for deduplication, shared polls, and pagination loop detection. In-memory row permissions, filters, limits, aggregates, remote relationships, batching, pagination, and subscription polling run in Rust. The HTTP integration tests cover these behaviors, including session isolation for SOAP and REST responses.

For a relationship from a REST or SOAP response to a table, the Lean core resolves the table selection and applies table permissions. Rust adds the declared join-key equality predicates to the root scan and passes that scan to the core for SQL emission. The integration tests cover the conjunction, statement batching, and mapping results to response objects. For a table field backed by REST or SOAP, Rust projects the required columns using the mechanism for hand-written fields. The core checks those projections against column permissions. Rust groups the HTTP calls and maps the results back to the table rows.

`Scan` contains the resolved permission expression syntactically; the proof does not
interpret PostgreSQL or show that a permission expresses its author's intended policy.
`queryReads` covers user selection, filtering, ordering and aggregate columns; join
keys and the appended permission conjunct are excluded. `documentValues` walks the
raw resolved plan in document order and inserts each scan's permission values after
its user filter; it is not an independent selection acceptance checker.
For `admin`, `documentValues` is `rootValues schema root ++ selectionValues root`: the values of
the root's arguments, one per `{{name}}` marker of a native query in the order of the markers
or one per declared argument of a function, then the filter values of the selection. `bodySource_values` connects the filled statement to
`argumentValues`. Arguments are root-only: resolution rejects arguments on any other
selection, and relationship and `EXISTS` scans read a statement only when it has no
arguments.

The statement of a native query and the function of `@function` are trusted input.
`resolve_declared` shows that the scan's text is the declared statement or call and
`compile_erase` that its arguments do not change the SQL text; nothing interprets the
statement or the function itself. A root field's body replaces the body of its type for the
root scan only (`field.body.getD table.body`), and its rows keep the permissions of the type.

`resolveSelection` and `runSelection` have a complete success characterization for
the schema supplied to them, and `resolve_accepts` and `run_accepts` for the schema, the
session and the selection. The choice of an error variant is outside both.

`queryAuthorized` reads the raw plan, before any permission is inserted. It doesn't call
`guardQuery`. For a role other than `admin` it requires that every scan of the plan reads a
declared source, that the scan's role condition binds the session and resolves, that every
scan inside that condition already carries the role condition of its own target, and that the
role sees every column the plan reads. The row limits never cause a rejection:
`guardQuery_valid` proves that a guarded plan satisfies them. The raw plan exists exactly
when `acceptsSelection` accepts the selection for the role's visible schema.

The condition on the scans inside a role condition is syntactic. For example, a permission on
table `t` containing a relationship predicate `u.id IS NOT NULL` can resolve while table `u`
requires `u.id = 1`; `queryAuthorized` is false for a query of `t` and the final validator
rejects it with `InvalidPermission`.

`resolve_limits` concerns the plan of a query. A mutation's `returning` relationships take the
same bounds through `guardNodes`; the limited-role mutation fixtures test them. The
statement does not interpret `LIMIT` or the `nodes` slice in PostgreSQL; the fixtures compare
the results with Hasura v2.51.6.

## Write and returning boundaries

`runWrite` resolves a `WriteInput` to a `WritePlan` and emits that plan. The permission
statements concern these trees. `WriteCheck.abort` is distinct from `unchecked`;
`writeCheckToks` emits the integer cast that fails the PostgreSQL statement. SQL execution
and the mapping of this node to PostgreSQL's error behavior are tested, not proved.

`writeColumnAllowed` requires a declared scalar mapping and membership in either the
operation's allowed user columns or its preset columns. `resolveWrite_user_columns`
separately excludes preset columns from supplied inputs. `resolveWrite_tables` identifies
the exact role, target and operation in the permission catalog.
`resolveWrite_declared` connects that logical target to the physical SQL schema and table.

A conflict update is a separate `ConflictPlan`. `resolveWrite_conflict` proves that
`writePermitted` accepts its `conflictAsWrite` projection, whose operation is `update`;
this checks the update permission, update row condition, aborting update check and written
columns. `resolveConflict` checks user conflict columns against the update permission
and excludes presets. An inserted row uses the insert check; a conflicting updated row
uses the update check. PostgreSQL's `xmax` distinguishes these branches in `RETURNING`.

A mutation's top-level returning rows read the changed-row CTE. They are deliberately
excluded from `resolveWrite_returning_conditions`, which quantifies over `nodesScans`
and their predicate scans. Top-level projected columns remain checked by
`returningPermitted`. The same `scanPermitted_condition` lemma used by
`resolve_scan_conditions` proves the mutation statement for relationships and aggregates.
`resolve_scan_conditions` itself continues to describe query resolution.

SQL lowering redirects returning scans of the modified target to a post-operation
snapshot CTE. The validated plan retains its declared table names and role predicates;
`snapshotNode` and `snapshotPredicate` lower these sources for execution. This lowering,
including the primary-key self-join that keeps original tuple identifiers for updates and
deletes and the primary keys for conflicts, is outside the read-scan theorem.
Differential fixtures cover relationships that return to the modified table after insert,
update, delete and conflict update; concurrent-transaction tests cover update and delete.

`resolveWrite_validated`, `resolveWrite_secure` and `resolveWrite_conflict` expose the
final validators for the audit. `runWrite_accepts` restates success through a map over
resolution; it is not an independent input acceptance specification. `emitWrite_slots`
is an instance of `slots_numbered`. These supporting statements are not counted again.
`emitWrite_params` and `runWrite_params` are counted: they fix which values a write statement
binds and in which order. They don't interpret the statement, and acceptance of a write input
has no independent specification.

## Mutation audit

The strict audit (`audit/Audit/Compiler.lean`, `Permissions.lean`, `Acceptance.lean` and
`Writes.lean`) targets forty-two functions: 263 mutations (253 across the thirty-nine
read, permission and acceptance functions plus 10 across the three write-permission
insertion functions), 181 killed (171 plus 10), zero holes, 22 equivalent on sampled
inputs, zero untested, zero timed out and 60 stillborn.
`make survey` reports the functions outside the strict audit:

| Group | Functions | Mutations | Killed | Holes | Equivalent on sampled inputs | Untested | Timed out | Stillborn |
|---|---|---|---|---|---|---|---|---|
| SQL emission | 8 | 180 | 26 | 101 | 2 | 0 | 0 | 51 |
| Selection resolution | 2 | 139 | 34 | 16 | 33 | 0 | 0 | 56 |
| Permission resolution | 3 | 2 | 1 | 0 | 1 | 0 | 0 | 0 |
| Write emission | 3 | 92 | 22 | 57 | 10 | 0 | 0 | 3 |
| Write resolution | 3 | 57 | 1 | 20 | 32 | 0 | 0 | 4 |
| Total | 19 | 470 | 84 | 194 | 78 | 0 | 0 | 114 |

The survey uses 1000 samples and a 30-second deadline per mutation. Equivalence is sampled output equality, not a proved equivalence.

The write emission group (`insertToks`, `writeBodyToks`, `emitWrite`) is checked by
`insertToks_values`, `writeBodyToks_values`, `emitWrite_params` and `emitWrite_slots`. They
fix the bound values, their order and the placeholder numbering; its 57 holes change SQL text
and keep the parameters. The write
resolution group (`resolveWriteRaw`, `resolveWrite`, `runWrite`) is checked by
`resolveWrite_secure`, `runWrite_accepts` and `runWrite_params`; its 20 holes change which inputs are
accepted, because these statements constrain successful plans rather than write
acceptance. `runWrite := fun _ _ _ _ => default` is killed by `runWrite_accepts`.

The write insertion audit targets `applyWriteCondition`, `applyWriteCheck` and
`applyWritePermission`: ten mutations, all killed, with no hole, untested mutation,
timeout or stillborn mutation. Hand-written mutations replacing the check with
`unchecked` and replacing the update/delete condition with the user condition fail
`applyWriteCheck_exact` and `applyWriteCondition_exact` respectively, as well as the
corresponding projection of `applyWritePermission_conditions`. Manual failures are
reported separately from automatic kills.

The row limit audit targets `capLimit`, `limitScan`, `listScan`, `limitNodes` and
`listChildren`: 25 mutations, 21 killed and 4 stillborn, with no hole, equivalent, untested or
timed-out mutation. The mutations that drop the bound are among the killed ones:
`capLimit := fun _ x => x`, `limitScan := fun _ x => x`, `listScan := fun _ _ x => x`,
`limitNodes := fun _ x => x` and `listChildren := fun _ _ x => x`.
