leanfran::lean! {
    /// The compiler core: SQL tokens, the query plan and its resolution against a schema.
    pub mod model;
    r#"
    inductive Value where
      | int (v : Int)
      | text (v : String)
      | bool (v : Bool)
      | float (bits : UInt64)
      | null
      deriving DecidableEq, Repr

    inductive Lex where
      | raw (text : String)
      | ident (name : String)
      | col (qualifier name : String)
      | nat (n : Nat)
      | string (text : String)
      deriving DecidableEq, Repr

    inductive Tok where
      | lex (l : Lex)
      | param (v : Value)
      deriving DecidableEq, Repr

    inductive Piece where
      | text (s : String)
      | slot (index : Nat)
      deriving DecidableEq, Repr

    structure Compiled where
      sql : String
      params : List Value
      deriving DecidableEq, Repr

    def quoteChars : List Char → List Char
      | [] => ['"']
      | c :: cs => if c = '"' then '"' :: '"' :: quoteChars cs else c :: quoteChars cs

    def unquoteChars : List Char → Option (List Char × List Char)
      | [] => none
      | [c] => if c = '"' then some ([], []) else none
      | c :: d :: cs =>
        if c = '"' then
          if d = '"' then (unquoteChars cs).map fun (name, rest) => ('"' :: name, rest)
          else some ([], d :: cs)
        else (unquoteChars (d :: cs)).map fun (name, rest) => (c :: name, rest)

    def quote (name : String) : String := String.ofList ('"' :: quoteChars name.toList)

    def quoteStringChars : List Char → List Char
      | [] => ['\'']
      | c :: cs => if c = '\'' then '\'' :: '\'' :: quoteStringChars cs else c :: quoteStringChars cs

    def unquoteStringChars : List Char → Option (List Char × List Char)
      | [] => none
      | [c] => if c = '\'' then some ([], []) else none
      | c :: d :: cs =>
        if c = '\'' then
          if d = '\'' then (unquoteStringChars cs).map fun (name, rest) => ('\'' :: name, rest)
          else some ([], d :: cs)
        else (unquoteStringChars (d :: cs)).map fun (name, rest) => (c :: name, rest)

    def quoteString (name : String) : String := String.ofList ('\'' :: quoteStringChars name.toList)

    def lexText : Lex → String
      | .raw text => text
      | .ident name => quote name
      | .col qualifier name => quote qualifier ++ "." ++ quote name
      | .nat n => toString n
      | .string text => quoteString text

    def lift (lexes : List Lex) : List Tok := lexes.map .lex

    def tokValue : Tok → Option Value
      | .lex _ => none
      | .param v => some v

    def eraseTok : Tok → Tok
      | .lex l => .lex l
      | .param _ => .param (.int 0)

    def assignStep (state : List Piece × Nat) : Tok → List Piece × Nat
      | .lex l => (.text (lexText l) :: state.1, state.2)
      | .param _ => (.slot state.2 :: state.1, state.2 + 1)

    def assign (toks : List Tok) : List Piece := (toks.foldl assignStep ([], 1)).1.reverse

    def pieceSlot : Piece → Option Nat
      | .text _ => none
      | .slot index => some index

    def pieceText : Piece → String
      | .text s => s
      | .slot index => "$" ++ toString index

    def slots (toks : List Tok) : List Nat := (assign toks).filterMap pieceSlot

    def render (toks : List Tok) : Compiled :=
      { sql := " ".intercalate ((assign toks).map pieceText), params := toks.filterMap tokValue }

    theorem unquote_quote (name rest : List Char) (h : rest.head? ≠ some '"') :
        unquoteChars (quoteChars name ++ rest) = some (name, rest) := by
      induction name with
      | nil =>
        cases rest with
        | nil => simp [quoteChars, unquoteChars]
        | cons d rest =>
          have : d ≠ '"' := by simpa using h
          simp [quoteChars, unquoteChars, this]
      | cons c name ih =>
        by_cases hc : c = '"'
        · simp [quoteChars, unquoteChars, hc, ih]
        · cases hq : quoteChars name ++ rest with
          | nil => simp [hq, unquoteChars] at ih
          | cons d tail => simp [quoteChars, unquoteChars, hc, hq, ← ih]

    theorem unquote_quoteChars (name : List Char) : unquoteChars (quoteChars name) = some (name, []) := by
      simpa using unquote_quote name [] (by simp)

    theorem unquote_quoteString (name rest : List Char) (h : rest.head? ≠ some '\'') :
        unquoteStringChars (quoteStringChars name ++ rest) = some (name, rest) := by
      induction name with
      | nil =>
        cases rest with
        | nil => simp [quoteStringChars, unquoteStringChars]
        | cons d rest =>
          have : d ≠ '\'' := by simpa using h
          simp [quoteStringChars, unquoteStringChars, this]
      | cons c name ih =>
        by_cases hc : c = '\''
        · simp [quoteStringChars, unquoteStringChars, hc, ih]
        · cases hq : quoteStringChars name ++ rest with
          | nil => simp [hq, unquoteStringChars] at ih
          | cons d tail => simp [quoteStringChars, unquoteStringChars, hc, hq, ← ih]

    theorem unquote_quoteStringChars (name : List Char) : unquoteStringChars (quoteStringChars name) = some (name, []) := by
      simpa using unquote_quoteString name [] (by simp)

    theorem assign_foldl (toks : List Tok) (acc : List Piece) (next : Nat) :
        ((toks.foldl assignStep (acc, next)).1.reverse).filterMap pieceSlot
          = acc.reverse.filterMap pieceSlot ++ List.range' next (toks.filterMap tokValue).length := by
      induction toks generalizing acc next with
      | nil => simp
      | cons t toks ih =>
        cases t <;> simp [assignStep, ih, tokValue, pieceSlot, List.filterMap, List.range'_succ]

    theorem slots_numbered (toks : List Tok) :
        slots toks = List.range' 1 (render toks).params.length := by
      have h := assign_foldl toks [] 1
      simpa [slots, assign, render] using h

    theorem assign_erase_foldl (toks : List Tok) (state : List Piece × Nat) :
        (toks.map eraseTok).foldl assignStep state = toks.foldl assignStep state := by
      induction toks generalizing state with
      | nil => rfl
      | cons t toks ih => cases t <;> simp [eraseTok, assignStep, ih]

    theorem render_erase (toks : List Tok) : (render (toks.map eraseTok)).sql = (render toks).sql := by
      simp [render, assign, assign_erase_foldl]

    theorem lift_values (lexes : List Lex) : (lift lexes).filterMap tokValue = [] := by
      induction lexes with
      | nil => rfl
      | cons l lexes ih => simp [lift, tokValue, List.filterMap]

    theorem lift_erase (lexes : List Lex) : (lift lexes).map eraseTok = lift lexes := by
      induction lexes with
      | nil => rfl
      | cons l lexes ih => simp [lift, eraseTok]

    inductive Direction where
      | asc
      | desc
      | ascNullsFirst
      | ascNullsLast
      | descNullsFirst
      | descNullsLast
      deriving DecidableEq, Repr

    inductive Kind where
      | object
      | array
      | aggregate
      deriving DecidableEq, Repr

    inductive Comparison where
      | eq | neq | gt | gte | lt | lte | like | nlike | ilike | nilike
      deriving DecidableEq, Repr

    inductive Expression (R V : Type) where
      | compare (field : String) (op : Comparison) (value : V)
      | member (field : String) (negated : Bool) (values : List V)
      | isNull (field : String) (value : Bool)
      | and (children : List (Expression R V))
      | or (children : List (Expression R V))
      | not (child : Expression R V)
      | relation (reference : R) (child : Expression R V)
      deriving Repr

    mutual
    def expressionValues {R V : Type} : Expression R V → List V
      | .compare _ _ v => [v]
      | .member _ _ vs => vs
      | .isNull _ _ => []
      | .and es | .or es => expressionsValues es
      | .not e | .relation _ e => expressionValues e
    def expressionsValues {R V : Type} : List (Expression R V) → List V
      | [] => []
      | e :: es => expressionValues e ++ expressionsValues es
    end

    mutual
    def eraseExpression {R : Type} : Expression R Value → Expression R Value
      | .compare f op _ => .compare f op (.int 0)
      | .member f neg vs => .member f neg (vs.map fun _ => .int 0)
      | .isNull f b => .isNull f b
      | .and es => .and (eraseExpressions es)
      | .or es => .or (eraseExpressions es)
      | .not e => .not (eraseExpression e)
      | .relation r e => .relation r (eraseExpression e)
    def eraseExpressions {R : Type} : List (Expression R Value) → List (Expression R Value)
      | [] => []
      | e :: es => eraseExpression e :: eraseExpressions es
    end

    inductive Source where
      | table (schema table : String)
      | tokens (toks : List Tok)
      deriving DecidableEq, Repr

    def sourceValues : Source → List Value
      | .table _ _ => []
      | .tokens toks => toks.filterMap tokValue

    def eraseSource : Source → Source
      | .table schema table => .table schema table
      | .tokens toks => .tokens (toks.map eraseTok)

    mutual
    inductive Predicate where
      | compare (field : String) (op : Comparison) (value : Value)
      | member (field : String) (negated : Bool) (values : List Value)
      | isNull (field : String) (value : Bool)
      | and (children : List Predicate)
      | or (children : List Predicate)
      | not (child : Predicate)
      | exists (scan : Scan) (parent child : List String)
      deriving Repr
    inductive Scan where
      | mk (name : String) (source : Source) (conds : Predicate) (order : List (String × Direction))
          (limit offset : Option Nat)
      deriving Repr
    end

    def Scan.name : Scan → String | .mk name _ _ _ _ _ => name
    def Scan.source : Scan → Source | .mk _ source _ _ _ _ => source
    def Scan.conds : Scan → Predicate | .mk _ _ conds _ _ _ => conds
    def Scan.order : Scan → List (String × Direction) | .mk _ _ _ order _ _ => order
    def Scan.limit : Scan → Option Nat | .mk _ _ _ _ limit _ => limit
    def Scan.offset : Scan → Option Nat | .mk _ _ _ _ _ offset => offset

    mutual
    def predicateValues : Predicate → List Value
      | .compare _ _ v => [v]
      | .member _ _ vs => vs
      | .isNull _ _ => []
      | .and es | .or es => predicatesValues es
      | .not e => predicateValues e
      | .exists (.mk _ source conds _ _ _) _ _ => sourceValues source ++ predicateValues conds
    def predicatesValues : List Predicate → List Value
      | [] => []
      | e :: es => predicateValues e ++ predicatesValues es
    end

    mutual
    def erasePredicate : Predicate → Predicate
      | .compare f op _ => .compare f op (.int 0)
      | .member f neg vs => .member f neg (vs.map fun _ => .int 0)
      | .isNull f b => .isNull f b
      | .and es => .and (erasePredicates es)
      | .or es => .or (erasePredicates es)
      | .not e => .not (erasePredicate e)
      | .exists (.mk name source conds order limit offset) parent child =>
        .exists (.mk name (eraseSource source) (erasePredicate conds) order limit offset) parent child
    def erasePredicates : List Predicate → List Predicate
      | [] => []
      | e :: es => erasePredicate e :: erasePredicates es
    end

    def comparisonText : Comparison → String
      | .eq => "=" | .neq => "<>" | .gt => ">" | .gte => ">=" | .lt => "<" | .lte => "<="
      | .like => "LIKE" | .nlike => "NOT LIKE" | .ilike => "ILIKE" | .nilike => "NOT ILIKE"

    def paramToks : List Value → List Tok
      | [] => []
      | v :: vs => .param v :: vs.flatMap (fun x => [.lex (.raw ","), .param x])

    def sourceLex (schema table : String) : Lex :=
      if schema == "" then .ident table else .col schema table

    def sourceToks : Source → List Tok
      | .table schema table => lift [sourceLex schema table]
      | .tokens toks => toks

    theorem sourceToks_table (schema table : String) : sourceToks (.table schema table) = [.lex (sourceLex schema table)] := rfl

    theorem sourceToks_tokens (toks : List Tok) : sourceToks (.tokens toks) = toks := rfl

    theorem sourceToks_values (source : Source) : (sourceToks source).filterMap tokValue = sourceValues source := by
      cases source <;> simp [sourceToks, sourceValues, lift_values]

    theorem sourceToks_erase (source : Source) : (sourceToks source).map eraseTok = sourceToks (eraseSource source) := by
      cases source <;> simp [sourceToks, eraseSource, lift_erase]

    mutual
    def expressionToks (depth : Nat) (qualifier : String) : Predicate → List Tok
      | .compare field op v => lift [.col qualifier field, .raw (comparisonText op)] ++ [.param v]
      | .member field neg vs =>
        if vs.isEmpty then lift [.raw (if neg then "true" else "false")]
        else lift [.col qualifier field, .raw (if neg then "NOT IN (" else "IN (")]
          ++ paramToks vs ++ lift [.raw ")"]
      | .isNull field b => lift [.col qualifier field, .raw (if b then "IS NULL" else "IS NOT NULL")]
      | .and es => lift [.raw "( true"] ++ expressionsToks depth qualifier "AND" es ++ lift [.raw ")"]
      | .or es => lift [.raw "( false"] ++ expressionsToks depth qualifier "OR" es ++ lift [.raw ")"]
      | .not e => lift [.raw "NOT ("] ++ expressionToks depth qualifier e ++ lift [.raw ")"]
      | .exists (.mk _ source e _ _ _) parent child =>
        let alias := "e" ++ toString depth
        lift [.raw "EXISTS (SELECT 1 FROM"] ++ sourceToks source ++ lift ([.raw "AS", .ident alias,
          .raw "WHERE true"] ++ (parent.zip child).flatMap (fun pair =>
            [.raw "AND", .col alias pair.2, .raw "=", .col qualifier pair.1]) ++ [.raw "AND ("])
          ++ expressionToks (depth + 1) alias e ++ lift [.raw "))"]
    def expressionsToks (depth : Nat) (qualifier op : String) : List (Predicate) → List Tok
      | [] => []
      | e :: es => lift [.raw op, .raw "("] ++ expressionToks depth qualifier e ++ lift [.raw ")"]
          ++ expressionsToks depth qualifier op es
    end

    theorem paramToks_values (vs : List Value) : (paramToks vs).filterMap tokValue = vs := by
      cases vs <;> simp [paramToks, tokValue, List.filterMap_flatMap, List.filterMap]

    theorem paramToks_erase (vs : List Value) :
        (paramToks vs).map eraseTok = paramToks (vs.map fun _ => .int 0) := by
      cases vs <;> simp [paramToks, eraseTok, List.map_flatMap, List.flatMap_map]

    mutual
    theorem expressionToks_values (depth : Nat) (q : String) (e : Predicate) :
        (expressionToks depth q e).filterMap tokValue = predicateValues e := by
      cases e
      case «exists» scan parent child =>
        cases scan
        simp [expressionToks, predicateValues, lift_values, sourceToks_values, expressionToks_values]
      all_goals simp only [expressionToks, predicateValues]
      all_goals try split
      all_goals simp_all [lift_values, paramToks_values, tokValue, List.filterMap, expressionToks_values, expressionsToks_values]
    theorem expressionsToks_values (depth : Nat) (q op : String) (es : List (Predicate)) :
        (expressionsToks depth q op es).filterMap tokValue = predicatesValues es := by
      cases es <;> simp [expressionsToks, predicatesValues, lift_values, expressionToks_values, expressionsToks_values]
    end

    mutual
    theorem expressionToks_erase (depth : Nat) (q : String) (e : Predicate) :
        (expressionToks depth q e).map eraseTok = expressionToks depth q (erasePredicate e) := by
      cases e
      case «exists» scan parent child =>
        cases scan
        simp [expressionToks, erasePredicate, lift_erase, sourceToks_erase, expressionToks_erase]
      all_goals simp only [expressionToks, erasePredicate]
      all_goals try split
      all_goals simp_all [lift_erase, paramToks_erase, eraseTok, expressionToks_erase, expressionsToks_erase]
    theorem expressionsToks_erase (depth : Nat) (q op : String) (es : List (Predicate)) :
        (expressionsToks depth q op es).map eraseTok = expressionsToks depth q op (erasePredicates es) := by
      cases es <;> simp [expressionsToks, erasePredicates, lift_erase, expressionToks_erase, expressionsToks_erase]
    end

    inductive AggregateOp where
      | sum | avg | min | max
      deriving DecidableEq, Repr

    def aggregateText : AggregateOp → String
      | .sum => "sum(" | .avg => "avg(" | .min => "min(" | .max => "max("

    inductive Leaf where
      | column (name : String)
      | typename (name : String)
      | count
      | metric (op : AggregateOp) (name : String)
      deriving DecidableEq, Repr

    def leafLex (qualifier : String) : Leaf → List Lex
      | .column name => [.col qualifier name]
      | .typename name => [.string name]
      | .count => [.raw "count(", .ident qualifier, .raw ".*)"]
      | .metric op name => [.raw (aggregateText op), .col qualifier name, .raw ")"]

    inductive Node where
      | group (alias : String) (children : List Node)
      | nodes (alias : String) (order : List (String × Direction)) (limit : Option Nat) (children : List Node)
      | column (alias : String) (column : Leaf)
      | relation (alias : String) (kind : Kind) (scan : Scan) (parent child : List String)
          (children : List Node)
      deriving Repr

    structure Query where
      kind : Kind
      scan : Scan
      children : List Node
      deriving Repr

    def tName (depth : Nat) : String := "t" ++ toString depth

    def rName (depth : Nat) : String := "r" ++ toString depth

    def cName (index : Nat) : String := "c" ++ toString index

    def kName (index : Nat) : String := "k" ++ toString index

    def commas : List (List Lex) → List Lex
      | [] => []
      | [x] => x
      | x :: y :: rest => x ++ [.raw ","] ++ commas (y :: rest)

    def directionText : Direction → String
      | .asc => "ASC NULLS LAST"
      | .desc => "DESC NULLS FIRST"
      | .ascNullsFirst => "ASC NULLS FIRST"
      | .ascNullsLast => "ASC NULLS LAST"
      | .descNullsFirst => "DESC NULLS FIRST"
      | .descNullsLast => "DESC NULLS LAST"

    def orderLex (qualifier : String) (order : List (String × Direction)) : List Lex :=
      if order.isEmpty then []
      else .raw "ORDER BY" :: commas (order.map fun o => [.col qualifier o.1, .raw (directionText o.2)])

    def limitLex : Option Nat → List Lex
      | none => []
      | some n => [.raw "LIMIT", .nat n]

    def offsetLex : Option Nat → List Lex
      | none => []
      | some n => [.raw "OFFSET", .nat n]

    def scanToks (scan : Scan) (link : List Lex) : List Tok :=
      lift [.raw "SELECT \"s\".* FROM"] ++ sourceToks scan.source ++ lift ([.raw "AS \"s\" WHERE"] ++ link)
        ++ lift [.raw "AND ("] ++ expressionToks 0 "s" scan.conds ++ lift [.raw ")"]
        ++ lift (orderLex "s" scan.order ++ limitLex scan.limit ++ offsetLex scan.offset)

    def isSet (set : Bool) (kind : Kind) (limit offset : Option Nat) : Bool :=
      set && kind != .object && limit.isNone && offset.isNone

    def emptyLeaf : Leaf → List Lex
      | .count => [.nat 0]
      | .typename name => [.string name]
      | _ => [.raw "null"]

    mutual
    def emptyField : Node → List Lex
      | .column alias leaf => emptyLeaf leaf ++ [.raw "AS", .ident alias]
      | .group alias children => emptyRow children ++ [.raw "AS", .ident alias]
      | .nodes alias _ _ _ => [.raw "'[]'::json AS", .ident alias]
      | .relation alias _ _ _ _ _ => [.raw "null AS", .ident alias]
    def emptyFields : List Node → List (List Lex)
      | [] => []
      | n :: ns => emptyField n :: emptyFields ns
    def emptyRow (children : List Node) : List Lex :=
      [.raw "row_to_json((SELECT \"%\" FROM (SELECT"] ++ commas (emptyFields children)
        ++ [.raw ") AS \"%\"))"]
    end

    mutual
    def fieldLex (depth index : Nat) (set : Bool) : Node → List Lex
      | .column alias column => leafLex (tName depth) column ++ [.raw "AS", .ident alias]
      | .group alias children => rowLex depth set children ++ [.raw "AS", .ident alias]
      | .nodes alias order limit _ =>
        match limit with
        | none =>
          [.raw "coalesce(json_agg(", .col (cName index) "j"] ++ orderLex (tName depth) order
            ++ [.raw "), '[]') AS", .ident alias]
        | some n =>
          [.raw "coalesce(array_to_json((array_agg(", .col (cName index) "j"] ++ orderLex (tName depth) order
            ++ [.raw "))[1:", .nat n, .raw "]), '[]') AS", .ident alias]
      | .relation alias kind scan _ _ children =>
        if isSet set kind scan.limit scan.offset then
          [.raw "coalesce(", .col (cName index) "j", .raw ","]
            ++ (if kind = .aggregate then emptyRow children else [.raw "'[]'::json"])
            ++ [.raw ") AS", .ident alias]
        else [.col (cName index) "j", .raw "AS", .ident alias]
    def fieldsFrom (depth index : Nat) (set : Bool) : List Node → List (List Lex)
      | [] => []
      | n :: ns => fieldLex depth index set n :: fieldsFrom depth (index + 1) set ns
    def rowLex (depth : Nat) (set : Bool) (children : List Node) : List Lex :=
      [.raw "row_to_json((SELECT \"%\" FROM (SELECT"] ++ commas (fieldsFrom depth 0 set children)
        ++ [.raw ") AS \"%\"))"]
    end

    def lateralLink (depth : Nat) (parent child : List String) : List Lex :=
      .raw "true" :: (parent.zip child).flatMap fun pair =>
        [.raw "AND", .col "s" pair.2, .raw "=", .col (tName depth) pair.1]

    def setLink (depth : Nat) (parent child : List String) : List Lex :=
      [.raw "("] ++ commas (child.map fun c => [.col "s" c]) ++ [.raw ") IN (SELECT"]
        ++ commas (parent.map fun p => [.ident p]) ++ [.raw "FROM", .ident (rName depth), .raw ")"]

    def keyLex (depth : Nat) (child : List String) : List Lex :=
      child.zipIdx.flatMap fun key => [.col (tName depth) key.1, .raw "AS", .ident (kName key.2), .raw ","]

    def onLex (depth index : Nat) (parent : List String) : List Lex :=
      .raw "true" :: parent.zipIdx.flatMap fun key =>
        [.raw "AND", .col (cName index) (kName key.2), .raw "=", .col (tName depth) key.1]

    def groupLex (depth : Nat) (child : List String) : List Lex :=
      commas (child.map fun c => [.col (tName depth) c])

    def lateralScan (kind : Kind) (scan : Scan) : Scan :=
      match kind with
      | .object => ⟨scan.name, scan.source, scan.conds, [], some 1, none⟩
      | .array | .aggregate => scan

    def lateralAgg (depth : Nat) (kind : Kind) (scan : Scan) (children : List Node) : List Lex :=
      match kind with
      | .object | .aggregate => rowLex depth false children
      | .array =>
        [.raw "coalesce(json_agg("] ++ rowLex depth false children ++ orderLex (tName depth) scan.order
          ++ [.raw "), '[]')"]

    def resultLex (depth : Nat) (set : Bool) (kind : Kind) (scan : Scan) (children : List Node) : List Lex :=
      if kind = .aggregate then rowLex depth set children
      else [.raw "coalesce(json_agg("] ++ rowLex depth set children ++ orderLex (tName depth) scan.order
        ++ [.raw "), '[]')"]

    mutual
    def joinToks (depth index : Nat) (set : Bool) : Node → List Tok
      | .column _ _ => []
      | .group _ children => joinsToks depth 0 set children
      | .nodes _ _ _ children =>
        lift ([.raw "LEFT JOIN LATERAL (SELECT"] ++ rowLex depth set children
          ++ [.raw "AS \"j\" FROM (SELECT true) AS \"_\""])
          ++ joinsToks depth 0 set children
          ++ lift [.raw ") AS", .ident (cName index), .raw "ON true"]
      | .relation _ kind scan parent child children =>
        if isSet set kind scan.limit scan.offset then
          lift [.raw "LEFT JOIN (WITH", .ident (rName (depth + 1)), .raw "AS ("]
            ++ scanToks scan (setLink depth parent child)
            ++ lift ([.raw ") SELECT"] ++ keyLex (depth + 1) child ++ resultLex (depth + 1) true kind scan children
              ++ [.raw "AS \"j\" FROM", .ident (rName (depth + 1)), .raw "AS", .ident (tName (depth + 1))])
            ++ joinsToks (depth + 1) 0 true children
            ++ lift ([.raw "GROUP BY"] ++ groupLex (depth + 1) child
              ++ [.raw ") AS", .ident (cName index), .raw "ON"] ++ onLex depth index parent)
        else
          lift ([.raw "LEFT JOIN LATERAL (SELECT"] ++ lateralAgg (depth + 1) kind scan children
              ++ [.raw "AS \"j\" FROM ("])
            ++ scanToks (lateralScan kind scan) (lateralLink depth parent child)
            ++ lift [.raw ") AS", .ident (tName (depth + 1))]
            ++ joinsToks (depth + 1) 0 false children
            ++ lift [.raw ") AS", .ident (cName index), .raw "ON true"]
    def joinsToks (depth index : Nat) (set : Bool) : List Node → List Tok
      | [] => []
      | n :: ns => joinToks depth index set n ++ joinsToks depth (index + 1) set ns
    end

    def emit (query : Query) : List Tok :=
      lift [.raw "WITH", .ident (rName 0), .raw "AS ("] ++ scanToks query.scan [.raw "true"]
        ++ lift ([.raw ") SELECT"] ++ resultLex 0 true query.kind query.scan query.children
          ++ [.raw "FROM", .ident (rName 0), .raw "AS", .ident (tName 0)])
        ++ joinsToks 0 0 true query.children

    def compile (query : Query) : Compiled := render (emit query)

    def placeholders (query : Query) : List Nat := slots (emit query)

    def scanValues (scan : Scan) : List Value := sourceValues scan.source ++ predicateValues scan.conds

    mutual
    def nodeValues : Node → List Value
      | .group _ children | .nodes _ _ _ children => nodesValues children
      | .column _ _ => []
      | .relation _ _ scan _ _ children => scanValues scan ++ nodesValues children
    def nodesValues : List Node → List Value
      | [] => []
      | n :: ns => nodeValues n ++ nodesValues ns
    end

    def queryValues (query : Query) : List Value := scanValues query.scan ++ nodesValues query.children

    def eraseScan (scan : Scan) : Scan := ⟨scan.name, eraseSource scan.source, erasePredicate scan.conds, scan.order, scan.limit, scan.offset⟩

    mutual
    def eraseNode : Node → Node
      | .group alias children => .group alias (eraseNodes children)
      | .nodes alias order limit children => .nodes alias order limit (eraseNodes children)
      | .column alias column => .column alias column
      | .relation alias kind scan parent child children =>
        .relation alias kind (eraseScan scan) parent child (eraseNodes children)
    def eraseNodes : List Node → List Node
      | [] => []
      | n :: ns => eraseNode n :: eraseNodes ns
    end

    def eraseQuery (query : Query) : Query :=
      { kind := query.kind, scan := eraseScan query.scan, children := eraseNodes query.children }

    theorem scanToks_values (scan : Scan) (link : List Lex) :
        (scanToks scan link).filterMap tokValue = scanValues scan := by
      simp [scanToks, scanValues, lift_values, sourceToks_values, expressionToks_values]

    theorem scanToks_erase (scan : Scan) (link : List Lex) :
        (scanToks scan link).map eraseTok = scanToks (eraseScan scan) link := by
      cases scan
      simp [scanToks, eraseScan, lift_erase, sourceToks_erase, expressionToks_erase, Scan.source, Scan.conds, Scan.order, Scan.limit, Scan.offset]

    theorem lateralScan_values (kind : Kind) (scan : Scan) :
        scanValues (lateralScan kind scan) = scanValues scan := by
      cases kind <;> cases scan <;> rfl

    theorem lateralScan_erase (kind : Kind) (scan : Scan) :
        eraseScan (lateralScan kind scan) = lateralScan kind (eraseScan scan) := by
      cases kind <;> cases scan <;> rfl

    mutual
    theorem joinToks_values (depth index : Nat) (set : Bool) (n : Node) :
        (joinToks depth index set n).filterMap tokValue = nodeValues n := by
      cases n with
      | column alias column => simp [joinToks, nodeValues]
      | relation alias kind scan parent child children =>
        simp only [joinToks, nodeValues]
        split <;>
          simp [lift_values, scanToks_values, lateralScan_values,
            joinsToks_values (depth + 1) 0 _ children]
      | group alias children => simpa [joinToks, nodeValues] using joinsToks_values depth 0 set children
      | nodes alias order limit children => simp [joinToks, nodeValues, lift_values, joinsToks_values depth 0 set children]
    theorem joinsToks_values (depth index : Nat) (set : Bool) (ns : List Node) :
        (joinsToks depth index set ns).filterMap tokValue = nodesValues ns := by
      cases ns with
      | nil => simp [joinsToks, nodesValues]
      | cons n ns =>
        simp [joinsToks, nodesValues, joinToks_values depth index set n,
          joinsToks_values depth (index + 1) set ns]
    end

    mutual
    theorem emptyField_erase (n : Node) : emptyField (eraseNode n) = emptyField n := by
      cases n with
      | column alias leaf => rfl
      | relation alias kind scan parent child children => simp [emptyField, eraseNode]
      | nodes alias order children => simp [emptyField, eraseNode]
      | group alias children => simp [emptyField, eraseNode, emptyRow_erase children]
    termination_by 2 * sizeOf n + 0
    decreasing_by all_goals simp_wf <;> omega

    theorem emptyFields_erase (ns : List Node) : emptyFields (eraseNodes ns) = emptyFields ns := by
      cases ns with
      | nil => rfl
      | cons n ns => simp [emptyFields, eraseNodes, emptyField_erase n, emptyFields_erase ns]
    termination_by 2 * sizeOf ns + 0
    decreasing_by all_goals simp_wf <;> omega

    theorem emptyRow_erase (ns : List Node) : emptyRow (eraseNodes ns) = emptyRow ns := by
      simp [emptyRow, emptyFields_erase ns]
    termination_by 2 * sizeOf ns + 1
    decreasing_by all_goals simp_wf <;> omega

    end

    mutual
    theorem fieldLex_erase (depth index : Nat) (set : Bool) (n : Node) :
        fieldLex depth index set (eraseNode n) = fieldLex depth index set n := by
      cases n with
      | column alias leaf => rfl
      | nodes alias order limit children => cases limit <;> simp [fieldLex, eraseNode]
      | relation alias kind scan parent child children =>
        cases scan
        simp [eraseNode, fieldLex, eraseScan, emptyRow_erase, Scan.limit, Scan.offset]
        rfl
      | group alias children => simp [eraseNode, fieldLex, rowLex_erase depth set children]
    termination_by 2 * sizeOf n + 0
    decreasing_by all_goals simp_wf <;> omega

    theorem fieldsFrom_erase (depth index : Nat) (set : Bool) (ns : List Node) :
        fieldsFrom depth index set (eraseNodes ns) = fieldsFrom depth index set ns := by
      cases ns with
      | nil => rfl
      | cons n ns => simp [eraseNodes, fieldsFrom, fieldLex_erase depth index set n,
          fieldsFrom_erase depth (index + 1) set ns]
    termination_by 2 * sizeOf ns + 0
    decreasing_by all_goals simp_wf <;> omega

    theorem rowLex_erase (depth : Nat) (set : Bool) (ns : List Node) :
        rowLex depth set (eraseNodes ns) = rowLex depth set ns := by
      simp [rowLex, fieldsFrom_erase depth 0 set ns]
    termination_by 2 * sizeOf ns + 1
    decreasing_by all_goals simp_wf <;> omega

    end

    theorem resultLex_erase (depth : Nat) (set : Bool) (kind : Kind) (scan : Scan) (ns : List Node) :
        resultLex depth set kind (eraseScan scan) (eraseNodes ns) = resultLex depth set kind scan ns := by
      cases scan
      simp [resultLex, rowLex_erase, eraseScan, Scan.order]

    theorem lateralAgg_erase (depth : Nat) (kind : Kind) (scan : Scan) (ns : List Node) :
        lateralAgg depth kind (eraseScan scan) (eraseNodes ns) = lateralAgg depth kind scan ns := by
      cases scan
      cases kind <;> simp [lateralAgg, rowLex_erase, eraseScan, Scan.order]

    mutual
    theorem joinToks_erase (depth index : Nat) (set : Bool) (n : Node) :
        (joinToks depth index set n).map eraseTok = joinToks depth index set (eraseNode n) := by
      cases n with
      | column alias column => simp [joinToks, eraseNode]
      | relation alias kind scan parent child children =>
        simp only [joinToks, eraseNode]
        have hlimit : (eraseScan scan).limit = scan.limit := rfl
        have hoffset : (eraseScan scan).offset = scan.offset := rfl
        rw [hlimit, hoffset]
        split <;>
          simp [lift_erase, scanToks_erase, lateralScan_erase, lateralAgg_erase,
            joinsToks_erase (depth + 1) 0 _ children, resultLex_erase]
      | group alias children => simpa [joinToks, eraseNode] using joinsToks_erase depth 0 set children
      | nodes alias order limit children => simp [joinToks, eraseNode, lift_erase, rowLex_erase, joinsToks_erase depth 0 set children]
    theorem joinsToks_erase (depth index : Nat) (set : Bool) (ns : List Node) :
        (joinsToks depth index set ns).map eraseTok = joinsToks depth index set (eraseNodes ns) := by
      cases ns with
      | nil => simp [joinsToks, eraseNodes]
      | cons n ns =>
        simp [joinsToks, eraseNodes, joinToks_erase depth index set n,
          joinsToks_erase depth (index + 1) set ns]
    end

    theorem emit_values (query : Query) : (emit query).filterMap tokValue = queryValues query := by
      simp [emit, queryValues, lift_values, scanToks_values, joinsToks_values]

    theorem emit_erase (query : Query) : (emit query).map eraseTok = emit (eraseQuery query) := by
      simp [emit, eraseQuery, lift_erase, scanToks_erase, joinsToks_erase, resultLex_erase]

    theorem compile_params (query : Query) : (compile query).params = queryValues query := by
      simp [compile, render, emit_values]

    theorem compile_erase (query : Query) : (compile (eraseQuery query)).sql = (compile query).sql := by
      simp [compile, ← emit_erase, render_erase]

    theorem placeholders_numbered (query : Query) :
        placeholders query = List.range' 1 (queryValues query).length := by
      have h := compile_params query
      simp only [compile] at h
      simp [placeholders, slots_numbered, h]

    theorem lateralScan_object (scan : Scan) :
        lateralScan .object scan = ⟨scan.name, scan.source, scan.conds, [], some 1, none⟩ := rfl

    theorem lateralScan_limit (kind : Kind) (scan : Scan) :
        (lateralScan kind scan).limit = (if kind = .object then some 1 else scan.limit) := by
      cases kind <;> cases scan <;> rfl

    theorem lateralScan_aggregate (scan : Scan) : lateralScan .aggregate scan = scan := rfl

    theorem lateralScan_array (scan : Scan) : lateralScan .array scan = scan := rfl

    structure Column where
      field : String
      column : String
      deriving DecidableEq, Repr

    structure Relation where
      field : String
      kind : Kind
      target : String
      parent : List String
      child : List String
      deriving DecidableEq, Repr

    inductive Part where
      | text (sql : String)
      | arg (name : String)
      deriving DecidableEq, Repr

    inductive Body where
      | relation
      | statement (parts : List Part) (parameters : List String)
      | function (schema name : String) (parameters : List String)
      deriving DecidableEq, Repr

    structure Table where
      name : String
      schema : String
      table : String
      columns : List Column
      relations : List Relation
      body : Body
      deriving DecidableEq, Repr

    inductive RootKind where
      | list | aggregate | single
      deriving DecidableEq, Repr

    structure RootField where
      field : String
      target : String
      kind : RootKind
      body : Option Body
      deriving DecidableEq, Repr

    inductive Operand where
      | literal (value : Value)
      | session (name : String)
      deriving DecidableEq, Repr

    structure Session where
      role : String
      variables : List (String × Value)
      deriving DecidableEq, Repr

    structure Permission where
      target : String
      role : String
      conds : Expression String Operand
      columns : List String
      aggregations : Bool
      limit : Option Nat
      deriving Repr

    structure Schema where
      tables : List Table
      roots : List RootField
      permissions : List Permission
      deriving Repr

    structure Order where
      field : String
      direction : Direction
      deriving DecidableEq, Repr

    structure Selection where
      alias : String
      name : String
      arguments : List (String × Value)
      conds : Option (Expression String Value)
      order : List Order
      limit : Option Nat
      offset : Option Nat
      children : List Selection
      deriving Repr

    inductive Error where
      | unknownRoot (name : String)
      | unknownType (name : String)
      | unknownField (type field : String)
      | columnArguments (type field : String)
      | objectArguments (type field : String)
      | invalidRelation (type field : String)
      | invalidSelection (type : String)
      | invalidFilter
      | missingSession (name : String)
      | invalidPermission (name : String)
      | invalidArguments (type : String)
      | tooDeep
      deriving DecidableEq, Repr

    def maxDepth : Nat := 32

    def maxFields : Nat := 1000

    def maxFilterDepth : Nat := 32

    def maxInValues : Nat := 1000

    def filterValues (f : Option (Expression String Value)) : List Value :=
      f.toList.flatMap expressionValues

    def rowAlias : String := "%"

    def findColumn (table : Table) (field : String) : Option String :=
      (table.columns.find? (·.field = field)).map (·.column)

    def findField (table : Table) (name : String) : Option Leaf :=
      if name = "__typename" then some (.typename table.name)
      else (findColumn table name).map Leaf.column

    def findRelation (table : Table) (field : String) : Option Relation :=
      table.relations.find? (·.field = field)

    def findTable (schema : Schema) (name : String) : Option Table :=
      schema.tables.find? (·.name = name)

    def scalarValid : Value → Bool
      | .null => false
      | .float bits => (bits / 4503599627370496) % 2048 != 2047
      | _ => true

    def membershipValid (vs : List Value) : Bool :=
      vs.length ≤ maxInValues && vs.all scalarValid

    def relationValid (relation : Relation) : Bool :=
      !relation.parent.isEmpty && relation.parent.length == relation.child.length

    def argumentValid (v : Value) : Bool := v == .null || scalarValid v

    def bodyParameters : Body → List String
      | .relation => []
      | .statement _ parameters => parameters
      | .function _ _ parameters => parameters

    def partValid (parameters : List String) : Part → Bool
      | .text _ => true
      | .arg name => parameters.contains name

    def bodyValid : Body → Bool
      | .relation => true
      | .statement parts parameters => parts.all (partValid parameters)
      | .function _ _ _ => true

    def acceptsArguments (body : Body) (arguments : List (String × Value)) : Bool :=
      bodyValid body && arguments.map (·.1) == bodyParameters body && arguments.all fun a => argumentValid a.2

    def partToks (arguments : List (String × Value)) : Part → List Tok
      | .text sql => [.lex (.raw sql)]
      | .arg name => [.param ((arguments.lookup name).getD .null)]

    def namedToks : List (String × Value) → List Tok
      | [] => []
      | [(name, value)] => [.lex (.ident name), .lex (.raw "=>"), .param value]
      | (name, value) :: rest => [.lex (.ident name), .lex (.raw "=>"), .param value, .lex (.raw ",")] ++ namedToks rest

    def callToks (schema name : String) (arguments : List (String × Value)) : List Tok :=
      lift [sourceLex schema name, .raw "("] ++ namedToks arguments ++ lift [.raw ")"]

    theorem namedToks_pair (name : String) (value : Value) (next : String × Value) (rest : List (String × Value)) :
        namedToks ((name, value) :: next :: rest) =
          [.lex (.ident name), .lex (.raw "=>"), .param value, .lex (.raw ",")] ++ namedToks (next :: rest) := rfl

    theorem namedToks_single (name : String) (value : Value) :
        namedToks [(name, value)] = [.lex (.ident name), .lex (.raw "=>"), .param value] := rfl

    theorem callToks_exact (schema name : String) (arguments : List (String × Value)) :
        callToks schema name arguments = lift [sourceLex schema name, .raw "("] ++ namedToks arguments ++ lift [.raw ")"] := rfl

    def bodySource (table : Table) (arguments : List (String × Value)) : Body → Source
      | .relation => .table table.schema table.table
      | .statement parts _ => .tokens (lift [.raw "("] ++ parts.flatMap (partToks arguments) ++ lift [.raw ")"])
      | .function schema name parameters =>
        .tokens (callToks schema name (parameters.map fun p => (p, (arguments.lookup p).getD .null)))

    def resolveSource (table : Table) (body : Body) (arguments : List (String × Value)) : Except Error Source :=
      if acceptsArguments body arguments then .ok (bodySource table arguments body)
      else .error (.invalidArguments table.name)

    def argumentValues (arguments : List (String × Value)) : Body → List Value
      | .relation => []
      | .statement parts _ => parts.filterMap fun p => match p with
        | .text _ => none
        | .arg name => some ((arguments.lookup name).getD .null)
      | .function _ _ parameters => parameters.map fun p => (arguments.lookup p).getD .null

    def partShape : Part → Tok
      | .text sql => .lex (.raw sql)
      | .arg _ => .param (.int 0)

    def templateToks : Body → List Tok
      | .relation => []
      | .statement parts _ => lift [.raw "("] ++ parts.map partShape ++ lift [.raw ")"]
      | .function schema name parameters => callToks schema name (parameters.map fun p => (p, .int 0))

    def sourceFits (table : Table) (body : Body) (source : Source) : Bool :=
      match body, source with
      | .relation, .table schema name => schema == table.schema && name == table.table
      | .relation, .tokens _ => false
      | _, .table _ _ => false
      | body, .tokens toks => toks.map eraseTok == templateToks body

    def tableBodies (schema : Schema) (table : Table) : List Body :=
      table.body :: schema.roots.filterMap fun root => if root.target = table.name then root.body else none

    def sourceDeclared (schema : Schema) (table : Table) (source : Source) : Bool :=
      (tableBodies schema table).any fun body => sourceFits table body source

    theorem tableBodies_iff (schema : Schema) (table : Table) (body : Body) :
        body ∈ tableBodies schema table ↔
          body = table.body ∨ ∃ root ∈ schema.roots, root.target = table.name ∧ root.body = some body := by
      simp only [tableBodies, List.mem_cons, List.mem_filterMap]
      constructor
      · rintro (h | ⟨root, member, h⟩)
        · exact Or.inl h
        · split at h
          · exact Or.inr ⟨root, member, by assumption, h⟩
          · cases h
      · rintro (h | ⟨root, member, target, h⟩)
        · exact Or.inl h
        · exact Or.inr ⟨root, member, by simp [target, h]⟩

    theorem sourceDeclared_iff (schema : Schema) (table : Table) (source : Source) :
        sourceDeclared schema table source = true ↔
          ∃ body ∈ tableBodies schema table, sourceFits table body source = true := by
      simp [sourceDeclared]

    theorem namedToks_values : (arguments : List (String × Value)) →
        (namedToks arguments).filterMap tokValue = arguments.map (·.2)
      | [] => rfl
      | [(_, _)] => rfl
      | (n, v) :: b :: rest => by
        have ih := namedToks_values (b :: rest)
        rw [show namedToks ((n, v) :: b :: rest) =
          [.lex (.ident n), .lex (.raw "=>"), .param v, .lex (.raw ",")] ++ namedToks (b :: rest) from rfl]
        simp only [List.cons_append, List.nil_append, List.filterMap_cons, tokValue, ih]
        rfl

    theorem namedToks_erase : (arguments : List (String × Value)) →
        (namedToks arguments).map eraseTok = namedToks (arguments.map fun a => (a.1, .int 0))
      | [] => rfl
      | [(_, _)] => rfl
      | (n, v) :: b :: rest => by
        have ih := namedToks_erase (b :: rest)
        rw [show namedToks ((n, v) :: b :: rest) =
          [.lex (.ident n), .lex (.raw "=>"), .param v, .lex (.raw ",")] ++ namedToks (b :: rest) from rfl]
        simp only [List.map_append, ih, List.map_cons]
        rfl

    theorem argumentValid_iff (v : Value) : argumentValid v = true ↔ v = .null ∨ scalarValid v = true := by
      simp [argumentValid]

    theorem acceptsArguments_iff (body : Body) (arguments : List (String × Value)) :
        acceptsArguments body arguments = true ↔
          bodyValid body = true ∧ arguments.map (·.1) = bodyParameters body ∧
            ∀ argument ∈ arguments, argumentValid argument.2 = true := by
      simp [acceptsArguments, and_assoc]

    theorem resolveSource_exact (table : Table) (body : Body) (arguments : List (String × Value)) :
        resolveSource table body arguments =
          if acceptsArguments body arguments then .ok (bodySource table arguments body)
          else .error (.invalidArguments table.name) := rfl

    theorem bodySource_values (table : Table) (arguments : List (String × Value)) (body : Body) :
        sourceValues (bodySource table arguments body) = argumentValues arguments body := by
      cases body with
      | relation => rfl
      | statement parts parameters =>
        simp only [bodySource, sourceValues, argumentValues, List.filterMap_append, lift_values, List.nil_append, List.append_nil]
        induction parts with
        | nil => rfl
        | cons p ps ih => cases p <;> simp_all [partToks, tokValue, List.filterMap_cons]
      | function schema name parameters =>
        simp [bodySource, sourceValues, argumentValues, callToks, lift_values, namedToks_values]

    theorem partToks_erase (arguments : List (String × Value)) (parts : List Part) :
        (parts.flatMap (partToks arguments)).map eraseTok = parts.map partShape := by
      induction parts with
      | nil => rfl
      | cons p ps ih => cases p <;> simp_all [partToks, partShape, eraseTok]

    theorem bodySource_fits (table : Table) (arguments : List (String × Value)) (body : Body) :
        sourceFits table body (bodySource table arguments body) = true := by
      cases body with
      | relation => simp [sourceFits, bodySource]
      | statement parts parameters =>
        simp [sourceFits, bodySource, templateToks, lift_erase, partToks_erase]
      | function schema name parameters =>
        simp [sourceFits, bodySource, templateToks, callToks, lift_erase, namedToks_erase, Function.comp_def]

    theorem argumentValues_empty (body : Body) (h : acceptsArguments body [] = true) :
        argumentValues [] body = [] := by
      cases body with
      | relation => rfl
      | statement parts parameters =>
        simp only [acceptsArguments, bodyValid, bodyParameters, List.map_nil, Bool.and_eq_true,
          List.all_eq_true, beq_iff_eq] at h
        obtain ⟨⟨valid, empty⟩, _⟩ := h
        subst empty
        simp only [argumentValues, List.filterMap_eq_nil_iff]
        intro p member
        cases p with
        | text sql => rfl
        | arg name => simpa [partValid] using valid _ member
      | function schema name parameters =>
        simp only [acceptsArguments, bodyValid, bodyParameters, List.map_nil, Bool.and_eq_true,
          beq_iff_eq] at h
        obtain ⟨⟨_, empty⟩, _⟩ := h
        subst empty
        rfl

    theorem resolveSource_ok (table : Table) (body : Body) (arguments : List (String × Value)) (source : Source)
        (h : resolveSource table body arguments = .ok source) :
        acceptsArguments body arguments = true ∧ source = bodySource table arguments body := by
      simp only [resolveSource] at h
      split at h
      · cases h; exact ⟨by assumption, rfl⟩
      · cases h

    theorem resolveSource_error (table : Table) (body : Body) (arguments : List (String × Value)) (e : Error)
        (h : resolveSource table body arguments = .error e) : acceptsArguments body arguments = false := by
      simp only [resolveSource] at h
      split at h
      · cases h
      · simp_all

    theorem resolveSource_empty (table : Table) (body : Body) (source : Source)
        (h : resolveSource table body [] = .ok source) : sourceValues source = [] := by
      obtain ⟨accepted, rfl⟩ := resolveSource_ok table body [] source h
      rw [bodySource_values, argumentValues_empty body accepted]

    mutual
    def resolveExpression (schema : Schema) (table : Table) (depth : Nat)
        (e : Expression String Value) : Except Error (Predicate) :=
        if maxFilterDepth < depth then .error .tooDeep
        else match e with
        | .compare field op v =>
          if !scalarValid v then .error .invalidFilter
          else match findColumn table field with
          | none => .error (.unknownField table.name field)
          | some column => .ok (.compare column op v)
        | .member field neg vs =>
          if !membershipValid vs then .error .invalidFilter
          else match findColumn table field with
          | none => .error (.unknownField table.name field)
          | some column => .ok (.member column neg vs)
        | .isNull field b =>
          match findColumn table field with
          | none => .error (.unknownField table.name field)
          | some column => .ok (.isNull column b)
        | .and es =>
          if maxFields < es.length then .error .invalidFilter
          else (resolveExpressions schema table (depth + 1) es).map Predicate.and
        | .or es =>
          if maxFields < es.length then .error .invalidFilter
          else (resolveExpressions schema table (depth + 1) es).map Predicate.or
        | .not e => (resolveExpression schema table (depth + 1) e).map Predicate.not
        | .relation name e =>
          match findRelation table name with
          | none => .error (.unknownField table.name name)
          | some relation =>
            if relation.kind = .aggregate then .error (.unknownField table.name name)
            else if !relationValid relation then .error (.invalidRelation table.name name)
            else match findTable schema relation.target with
            | none => .error (.unknownType relation.target)
            | some target =>
              match resolveSource target target.body [] with
              | .error err => .error err
              | .ok source =>
                (resolveExpression schema target (depth + 1) e).map fun out =>
                  .exists ⟨target.name, source, out, [], none, none⟩ relation.parent relation.child
    termination_by sizeOf e
    def resolveExpressions (schema : Schema) (table : Table) (depth : Nat)
        (es : List (Expression String Value)) : Except Error (List (Predicate)) :=
      match es with
      | [] => .ok []
      | e :: es =>
        match resolveExpression schema table depth e with
        | .error err => .error err
        | .ok out => (resolveExpressions schema table depth es).map (out :: ·)
    termination_by sizeOf es
    end

    def resolveFilter (schema : Schema) (table : Table) :
        Option (Expression String Value) → Except Error (Predicate)
      | none => .ok (.and [])
      | some e => resolveExpression schema table 0 e

    def resolveOrder (table : Table) : List Order → Except Error (List (String × Direction))
      | [] => .ok []
      | o :: os =>
        match findColumn table o.field with
        | none => .error (.unknownField table.name o.field)
        | some column =>
          match resolveOrder table os with
          | .error e => .error e
          | .ok rest => .ok ((column, o.direction) :: rest)

    def resolveScan (schema : Schema) (table : Table) (body : Body) (arguments : List (String × Value))
        (conds : Option (Expression String Value)) (order : List Order) (limit offset : Option Nat) :
        Except Error Scan :=
      match resolveSource table body arguments with
      | .error e => .error e
      | .ok source =>
        match resolveFilter schema table conds with
        | .error e => .error e
        | .ok conds =>
          match resolveOrder table order with
          | .error e => .error e
          | .ok order => .ok ⟨table.name, source, conds, order, limit, offset⟩

    def aliasValid (alias : String) : Bool :=
      alias ≠ "" && alias ≠ rowAlias && alias.utf8ByteSize ≤ 63

    def distinct : List String → Bool
      | [] => true
      | a :: rest => !rest.contains a && distinct rest

    def selectionValid (aliases : List String) : Bool :=
      !aliases.isEmpty && aliases.length ≤ maxFields && aliases.all aliasValid && distinct aliases

    def plain (selection : Selection) : Bool :=
      selection.conds.isNone && selection.order.isEmpty && selection.limit.isNone && selection.offset.isNone

    inductive Mode where
      | row | aggregate | summary | metric (op : AggregateOp)
      deriving DecidableEq, Repr

    def relationMode : Kind → Mode
      | .aggregate => .aggregate
      | _ => .row

    def summaryOp : String → Option AggregateOp
      | "sum" => some .sum | "avg" => some .avg | "min" => some .min | "max" => some .max
      | _ => none

    def modeLeaf (table : Table) (mode : Mode) (name : String) : Option Leaf :=
      match mode with
      | .row => findField table name
      | .summary => if name = "count" then some .count else none
      | .metric op => (findColumn table name).map (.metric op)
      | .aggregate => none

    def childMode (mode : Mode) (name : String) : Option Mode :=
      match mode with
      | .aggregate => if name = "aggregate" then some .summary else if name = "nodes" then some .row else none
      | .summary => (summaryOp name).map Mode.metric
      | _ => none

    mutual
    def resolveNode (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) : Selection → Except Error Node
      | ⟨alias, name, arguments, conds, order, limit, offset, children⟩ =>
        if !arguments.isEmpty then .error (.invalidArguments table.name) else
        match modeLeaf table mode name with
        | some column =>
          if conds.isNone && order.isEmpty && limit.isNone && offset.isNone && children.isEmpty then
            .ok (.column alias column)
          else .error (.columnArguments table.name name)
        | none =>
          match childMode mode name with
          | some next =>
            if maxDepth + 3 ≤ depth then .error .tooDeep
            else if !(conds.isNone && order.isEmpty && limit.isNone && offset.isNone) then
              .error (.columnArguments table.name name)
            else if !selectionValid (children.map (·.alias)) then .error (.invalidSelection table.name)
            else
              match resolveNodes schema table (depth + 1) next scanOrder children with
              | .error e => .error e
              | .ok nodes => .ok (if mode = .aggregate && name = "nodes" then .nodes alias scanOrder none nodes else .group alias nodes)
          | none =>
            if mode != .row then .error (.unknownField table.name name)
            else match findRelation table name with
            | none => .error (.unknownField table.name name)
            | some relation =>
              match findTable schema relation.target with
              | none => .error (.unknownType relation.target)
              | some target =>
                if maxDepth ≤ depth then .error .tooDeep
                else if relation.kind = .object && !(conds.isNone && order.isEmpty && limit.isNone && offset.isNone) then
                  .error (.objectArguments table.name name)
                else if !relationValid relation then .error (.invalidRelation table.name name)
                else if !selectionValid (children.map (·.alias)) then .error (.invalidSelection target.name)
                else
                  match resolveScan schema target target.body [] conds order limit offset with
                  | .error e => .error e
                  | .ok scan =>
                    match resolveNodes schema target (depth + 1) (relationMode relation.kind) scan.order children with
                    | .error e => .error e
                    | .ok nodes => .ok (.relation alias relation.kind scan relation.parent relation.child nodes)
    def resolveNodes (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) : List Selection → Except Error (List Node)
      | [] => .ok []
      | s :: ss =>
        match resolveNode schema table depth mode scanOrder s with
        | .error e => .error e
        | .ok node =>
          match resolveNodes schema table depth mode scanOrder ss with
          | .error e => .error e
          | .ok nodes => .ok (node :: nodes)
    end

    def resolveSelection (schema : Schema) (root : Selection) : Except Error Query :=
      match schema.roots.find? (·.field = root.name) with
      | none => .error (.unknownRoot root.name)
      | some field =>
        match findTable schema field.target with
        | none => .error (.unknownType field.target)
        | some table =>
          if !selectionValid (root.children.map (·.alias)) then .error (.invalidSelection table.name)
          else
            match resolveScan schema table (field.body.getD table.body) root.arguments root.conds root.order root.limit root.offset with
            | .error e => .error e
            | .ok scan =>
              let kind := match field.kind with
                | .list => Kind.array
                | .aggregate => Kind.aggregate
                | .single => Kind.object
              match resolveNodes schema table 0 (relationMode kind) scan.order root.children with
              | .error e => .error e
              | .ok children => .ok { kind, scan, children }

    def runSelection (schema : Schema) (root : Selection) : Except Error Compiled :=
      match resolveSelection schema root with
      | .error e => .error e
      | .ok query => .ok (compile query)

    mutual
    def selectionValues : Selection → List Value
      | ⟨_, _, _, conds, _, _, _, children⟩ => filterValues conds ++ selectionsValues children
    def selectionsValues : List Selection → List Value
      | [] => []
      | s :: ss => selectionValues s ++ selectionsValues ss
    end

    def rootValues (schema : Schema) (root : Selection) : List Value :=
      match schema.roots.find? (·.field = root.name) with
      | none => []
      | some field => match findTable schema field.target with
        | none => []
        | some table => argumentValues root.arguments (field.body.getD table.body)

    mutual
    theorem resolveExpression_values (schema : Schema) (table : Table) (depth : Nat)
        (e : Expression String Value) (out : Predicate)
        (h : resolveExpression schema table depth e = .ok out) :
        predicateValues out = expressionValues e := by
      cases e <;> simp only [resolveExpression] at h
      all_goals repeat' first | cases h | split at h
      all_goals try simp only [Except.map] at h
      all_goals repeat' first | cases h | split at h
      all_goals simp only [expressionValues, predicateValues]
      all_goals first
        | rfl
        | (rw [resolveSource_empty _ _ _ (by assumption), List.nil_append]
           exact resolveExpression_values _ _ _ _ _ (by assumption))
        | exact resolveExpression_values _ _ _ _ _ (by assumption)
        | exact resolveExpressions_values _ _ _ _ _ (by assumption)
    theorem resolveExpressions_values (schema : Schema) (table : Table) (depth : Nat)
        (es : List (Expression String Value)) (out : List (Predicate))
        (h : resolveExpressions schema table depth es = .ok out) :
        predicatesValues out = expressionsValues es := by
      cases es <;> simp only [resolveExpressions] at h
      all_goals repeat' first | cases h | split at h
      all_goals try simp only [Except.map] at h
      all_goals repeat' first | cases h | split at h
      all_goals simp only [expressionsValues, predicatesValues]
      all_goals first
        | rfl
        | rw [resolveExpression_values _ _ _ _ _ (by assumption),
            resolveExpressions_values _ _ _ _ _ (by assumption)]
    end

    theorem resolveFilter_values (schema : Schema) (table : Table) (f : Option (Expression String Value))
        (out : Predicate) (h : resolveFilter schema table f = .ok out) :
        predicateValues out = filterValues f := by
      cases f with
      | none => cases h; rfl
      | some e => simpa [resolveFilter, filterValues] using resolveExpression_values schema table 0 e out h

    theorem resolveScan_values (schema : Schema) (table : Table) (body : Body) (arguments : List (String × Value))
        (conds : Option (Expression String Value)) (order : List Order)
        (limit offset : Option Nat) (scan : Scan) (h : resolveScan schema table body arguments conds order limit offset = .ok scan) :
        scanValues scan = argumentValues arguments body ++ filterValues conds := by
      simp only [resolveScan] at h
      split at h
      · cases h
      · rename_i source hsource
        split at h
        · cases h
        · rename_i out hout
          split at h
          · cases h
          · cases h
            obtain ⟨_, rfl⟩ := resolveSource_ok _ _ _ _ hsource
            simp only [scanValues, Scan.source, Scan.conds, bodySource_values]
            rw [resolveFilter_values schema table conds out hout]

    theorem resolveScan_arguments (schema : Schema) (table : Table) (body : Body) (arguments : List (String × Value))
        (conds : Option (Expression String Value)) (order : List Order)
        (limit offset : Option Nat) (scan : Scan) (h : resolveScan schema table body arguments conds order limit offset = .ok scan) :
        acceptsArguments body arguments = true := by
      simp only [resolveScan] at h
      split at h
      · cases h
      · exact (resolveSource_ok _ _ _ _ (by assumption)).1

    mutual
    theorem resolveNode_values (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) (s : Selection)
        (n : Node) (h : resolveNode schema table depth mode scanOrder s = .ok n) :
        nodeValues n = selectionValues s := by
      obtain ⟨alias, name, arguments, conds, order, limit, offset, children⟩ := s
      simp only [resolveNode] at h
      all_goals repeat' first | cases h | split at h
      all_goals simp_all
      all_goals try split
      all_goals simp only [nodeValues, selectionValues, filterValues, Option.toList_none, List.flatMap_nil,
        List.nil_append, selectionsValues]
      all_goals first
        | rfl
        | exact resolveNodes_values _ _ _ _ _ _ _ (by assumption)
        | rw [resolveScan_values _ _ _ _ _ _ _ _ _ (by assumption),
            argumentValues_empty _ (resolveScan_arguments _ _ _ _ _ _ _ _ _ (by assumption)),
            resolveNodes_values _ _ _ _ _ _ _ (by assumption)]; rfl
    theorem resolveNodes_values (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) (ss : List Selection)
        (ns : List Node) (h : resolveNodes schema table depth mode scanOrder ss = .ok ns) :
        nodesValues ns = selectionsValues ss := by
      cases ss <;> simp only [resolveNodes] at h
      all_goals repeat' first | cases h | split at h
      all_goals simp only [nodesValues, selectionsValues]
      all_goals first
        | rfl
        | rw [resolveNode_values _ _ _ _ _ _ _ (by assumption),
            resolveNodes_values _ _ _ _ _ _ _ (by assumption)]
    end

    theorem resolveSelection_values (schema : Schema) (root : Selection) :
        match resolveSelection schema root with
        | .ok query => queryValues query = rootValues schema root ++ selectionValues root
        | .error _ => True := by
      split
      · rename_i query h
        simp only [resolveSelection] at h
        repeat' first | cases h | split at h
        rename_i field hfield _ table htable _ _ scan hscan _ children hchildren
        simp only [queryValues, rootValues, hfield, htable]
        rw [resolveScan_values _ _ _ _ _ _ _ _ _ hscan, resolveNodes_values _ _ _ _ _ _ _ hchildren]
        cases root; simp [selectionValues]
      · trivial

    theorem runSelection_params (schema : Schema) (root : Selection) :
        match runSelection schema root with
        | .ok compiled => compiled.params = rootValues schema root ++ selectionValues root
        | .error _ => True := by
      have h := resolveSelection_values schema root
      simp only [runSelection]
      split at h
      · rename_i query hq
        simp [hq, compile_params, h]
      · rename_i e hq
        simp [hq]

    def scanDeclared (schema : Schema) (name : String) (source : Source) : Bool :=
      schema.tables.any fun t => t.name == name && sourceDeclared schema t source

    mutual
    def expressionDeclared (schema : Schema) : Predicate → Bool
      | .compare _ _ _ | .member _ _ _ | .isNull _ _ => true
      | .and es | .or es => expressionsDeclared schema es
      | .not e => expressionDeclared schema e
      | .exists (.mk name source e _ _ _) _ _ => scanDeclared schema name source && expressionDeclared schema e
    def expressionsDeclared (schema : Schema) : List (Predicate) → Bool
      | [] => true
      | e :: es => expressionDeclared schema e && expressionsDeclared schema es
    end

    theorem source_declared (schema : Schema) (name : String) (table : Table) (body : Body)
        (arguments : List (String × Value)) (source : Source) (hfind : findTable schema name = some table)
        (hbody : body ∈ tableBodies schema table) (h : resolveSource table body arguments = .ok source) :
        scanDeclared schema table.name source = true := by
      obtain ⟨_, rfl⟩ := resolveSource_ok _ _ _ _ h
      refine List.any_eq_true.mpr ⟨table, List.mem_of_find?_eq_some hfind, ?_⟩
      simp only [Bool.and_eq_true, beq_self_eq_true, true_and, sourceDeclared, List.any_eq_true]
      exact ⟨body, hbody, bodySource_fits _ _ _⟩

    theorem body_declared (schema : Schema) (table : Table) : table.body ∈ tableBodies schema table := by
      simp [tableBodies]

    theorem root_body (schema : Schema) (name : String) (field : RootField) (table : Table)
        (hfield : schema.roots.find? (·.field = name) = some field) (htable : findTable schema field.target = some table) :
        field.body.getD table.body ∈ tableBodies schema table := by
      have hmem := List.mem_of_find?_eq_some hfield
      have hname : table.name = field.target := by simpa using List.find?_some htable
      cases hb : field.body with
      | none => simp [tableBodies]
      | some b =>
        simp only [Option.getD_some, tableBodies, List.mem_cons, List.mem_filterMap]
        exact Or.inr ⟨field, hmem, by simp [hname, hb]⟩

    mutual
    theorem resolveExpression_declared (schema : Schema) (table : Table) (depth : Nat)
        (e : Expression String Value) (out : Predicate)
        (h : resolveExpression schema table depth e = .ok out) :
        expressionDeclared schema out = true := by
      cases e <;> simp only [resolveExpression] at h
      all_goals repeat' first | cases h | split at h
      all_goals try simp only [Except.map] at h
      all_goals repeat' first | cases h | split at h
      all_goals simp only [expressionDeclared, Bool.and_eq_true]
      all_goals first
        | rfl
        | exact resolveExpression_declared _ _ _ _ _ (by assumption)
        | exact resolveExpressions_declared _ _ _ _ _ (by assumption)
        | exact ⟨source_declared _ _ _ _ _ _ (by assumption) (body_declared _ _) (by assumption),
            resolveExpression_declared _ _ _ _ _ (by assumption)⟩
    theorem resolveExpressions_declared (schema : Schema) (table : Table) (depth : Nat)
        (es : List (Expression String Value)) (out : List (Predicate))
        (h : resolveExpressions schema table depth es = .ok out) :
        expressionsDeclared schema out = true := by
      cases es <;> simp only [resolveExpressions] at h
      all_goals repeat' first | cases h | split at h
      all_goals try simp only [Except.map] at h
      all_goals repeat' first | cases h | split at h
      all_goals simp only [expressionsDeclared, Bool.and_eq_true]
      all_goals first
        | rfl
        | exact ⟨resolveExpression_declared _ _ _ _ _ (by assumption),
            resolveExpressions_declared _ _ _ _ _ (by assumption)⟩
    end

    theorem resolveFilter_declared (schema : Schema) (table : Table) (f : Option (Expression String Value))
        (out : Predicate) (h : resolveFilter schema table f = .ok out) :
        expressionDeclared schema out = true := by
      cases f with
      | none => cases h; rfl
      | some e => exact resolveExpression_declared schema table 0 e out h

    def declared (schema : Schema) (scan : Scan) : Bool :=
      scanDeclared schema scan.name scan.source && expressionDeclared schema scan.conds

    mutual
    def nodeScans : Node → List Scan
      | .group _ children | .nodes _ _ _ children => nodesScans children
      | .column _ _ => []
      | .relation _ _ scan _ _ children => scan :: nodesScans children
    def nodesScans : List Node → List Scan
      | [] => []
      | n :: ns => nodeScans n ++ nodesScans ns
    end

    def queryScans (query : Query) : List Scan := query.scan :: nodesScans query.children

    theorem findTable_declared (schema : Schema) (name : String) (table : Table) (body : Body)
        (arguments : List (String × Value))
        (conds : Option (Expression String Value)) (order : List Order) (limit offset : Option Nat) (scan : Scan)
        (hfind : findTable schema name = some table) (hbody : body ∈ tableBodies schema table)
        (hscan : resolveScan schema table body arguments conds order limit offset = .ok scan) : declared schema scan = true := by
      simp only [resolveScan] at hscan
      split at hscan
      · cases hscan
      · rename_i source hsource
        split at hscan
        · cases hscan
        · rename_i out hout
          split at hscan
          · cases hscan
          · cases hscan
            simp only [declared, Scan.name, Scan.source, Scan.conds, Bool.and_eq_true]
            exact ⟨source_declared _ _ _ _ _ _ hfind hbody hsource, resolveFilter_declared _ _ _ _ hout⟩

    mutual
    theorem resolveNode_declared (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) (s : Selection)
        (n : Node) (h : resolveNode schema table depth mode scanOrder s = .ok n) :
        (nodeScans n).all (declared schema) = true := by
      obtain ⟨alias, name, arguments, conds, order, limit, offset, children⟩ := s
      simp only [resolveNode] at h
      all_goals repeat' first | cases h | split at h
      all_goals try split
      all_goals simp only [nodeScans, List.all_nil, List.all_cons, Bool.and_eq_true]
      all_goals first
        | rfl
        | exact resolveNodes_declared _ _ _ _ _ _ _ (by assumption)
        | exact ⟨findTable_declared _ _ _ _ _ _ _ _ _ _ (by assumption) (body_declared _ _) (by assumption),
            resolveNodes_declared _ _ _ _ _ _ _ (by assumption)⟩
    theorem resolveNodes_declared (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) (ss : List Selection)
        (ns : List Node) (h : resolveNodes schema table depth mode scanOrder ss = .ok ns) :
        (nodesScans ns).all (declared schema) = true := by
      cases ss <;> simp only [resolveNodes] at h
      all_goals repeat' first | cases h | split at h
      all_goals simp only [nodesScans, List.all_nil, List.all_append, Bool.and_eq_true]
      all_goals first
        | rfl
        | exact ⟨resolveNode_declared _ _ _ _ _ _ _ (by assumption),
            resolveNodes_declared _ _ _ _ _ _ _ (by assumption)⟩
    end

    theorem resolveSelection_declared (schema : Schema) (root : Selection) :
        match resolveSelection schema root with
        | .ok query => (queryScans query).all (declared schema) = true
        | .error _ => True := by
      split
      · rename_i query h
        simp only [resolveSelection] at h
        repeat' first | cases h | split at h
        rename_i field hfield _ table htable _ _ _ _ _ _ _
        simp only [queryScans, List.all_cons, Bool.and_eq_true]
        exact ⟨findTable_declared _ _ _ _ _ _ _ _ _ _ htable (root_body _ _ _ _ hfield htable) (by assumption),
          resolveNodes_declared _ _ _ _ _ _ _ (by assumption)⟩
      · trivial

    theorem distinct_iff (aliases : List String) : distinct aliases = true ↔ aliases.Nodup := by
      induction aliases with
      | nil => simp [distinct]
      | cons a rest ih => simp [distinct, ih]

    theorem aliasValid_iff (alias : String) :
        aliasValid alias = true ↔ alias ≠ "" ∧ alias ≠ rowAlias ∧ alias.utf8ByteSize ≤ 63 := by
      simp [aliasValid, and_assoc]

    theorem selectionValid_iff (aliases : List String) :
        selectionValid aliases = true ↔
          aliases ≠ [] ∧ aliases.length ≤ maxFields ∧ (∀ a, a ∈ aliases → aliasValid a = true)
            ∧ aliases.Nodup := by
      simp [selectionValid, distinct_iff, and_assoc]

    theorem scalarValid_iff (v : Value) : scalarValid v = true ↔
        (v != .null && (match v with
          | .float bits => (bits / 4503599627370496) % 2048 != 2047
          | _ => true)) = true := by
      cases v <;> simp [scalarValid]

    theorem membershipValid_iff (vs : List Value) : membershipValid vs = true ↔
        vs.length ≤ maxInValues ∧ ∀ v ∈ vs, scalarValid v = true := by
      simp [membershipValid]

    theorem relationValid_iff (relation : Relation) :
        relationValid relation = true ↔
          relation.parent ≠ [] ∧ relation.parent.length = relation.child.length := by
      simp [relationValid]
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

    theorem success_map (result : Except ε α) (f : α → β) :
        (result.map f).isOk = result.isOk := by cases result <;> rfl

    mutual
    theorem resolveExpression_accepts (schema : Schema) (table : Table) (depth : Nat)
        (e : Expression String Value) :
        (resolveExpression schema table depth e).isOk = acceptsExpression schema table depth e := by
      cases e <;> simp only [resolveExpression, acceptsExpression]
      all_goals repeat' split
      all_goals try simp only [success_map]
      all_goals try (have := (resolveSource_ok _ _ _ _ (by assumption)).1)
      all_goals try (have := resolveSource_error _ _ _ _ (by assumption))
      all_goals simp_all [Except.isOk, Except.toBool, Bool.and_eq_true]
      all_goals first
        | omega
        | exact resolveExpression_accepts _ _ _ _
        | exact resolveExpressions_accepts _ _ _ _
    termination_by sizeOf e
    theorem resolveExpressions_accepts (schema : Schema) (table : Table) (depth : Nat)
        (es : List (Expression String Value)) :
        (resolveExpressions schema table depth es).isOk = acceptsExpressions schema table depth es := by
      cases es with
      | nil => simp [resolveExpressions, acceptsExpressions, Except.isOk, Except.toBool]
      | cons e es =>
        have he := resolveExpression_accepts schema table depth e
        have hes := resolveExpressions_accepts schema table depth es
        simp only [resolveExpressions, acceptsExpressions]
        split <;> try simp only [success_map]
        all_goals simp_all [Except.isOk, Except.toBool]
    termination_by sizeOf es
    end
    theorem resolveFilter_accepts (schema : Schema) (table : Table) (conds : Option (Expression String Value)) :
        (resolveFilter schema table conds).isOk = acceptsFilter schema table conds := by
      cases conds with
      | none => rfl
      | some e => exact resolveExpression_accepts schema table 0 e

    theorem resolveOrder_accepts (table : Table) (order : List Order) :
        (resolveOrder table order).isOk = acceptsOrder table order := by
      induction order with
      | nil => rfl
      | cons o os ih =>
        simp only [resolveOrder, acceptsOrder, List.all_cons]
        split
        · simp_all [Except.isOk, Except.toBool]
        · split <;> simp_all [Except.isOk, Except.toBool, acceptsOrder]

    theorem resolveOrder_error (table : Table) (order : List Order) :
        match resolveOrder table order with
        | .ok _ => True
        | .error e =>
          ((order.find? fun o => (findColumn table o.field).isNone).map
            fun o => Error.unknownField table.name o.field) = some e := by
      induction order with
      | nil => trivial
      | cons o os ih =>
        cases h : findColumn table o.field with
        | none => simp [resolveOrder, List.find?, h]
        | some column =>
          cases hr : resolveOrder table os with
          | ok _ => simp [resolveOrder, h, hr]
          | error _ => simpa [resolveOrder, List.find?, h, hr] using ih

    theorem resolveScan_accepts (schema : Schema) (table : Table) (body : Body) (arguments : List (String × Value))
        (conds : Option (Expression String Value)) (order : List Order) (limit offset : Option Nat) :
        (resolveScan schema table body arguments conds order limit offset).isOk =
          acceptsScan schema table body arguments conds order := by
      have hf := resolveFilter_accepts schema table conds
      have ho := resolveOrder_accepts table order
      simp only [resolveScan, acceptsScan]
      repeat' split
      all_goals try (have := (resolveSource_ok _ _ _ _ (by assumption)).1)
      all_goals try (have := resolveSource_error _ _ _ _ (by assumption))
      all_goals simp_all [Except.isOk, Except.toBool]

    mutual
    theorem resolveNode_accepts (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) (selection : Selection) :
        (resolveNode schema table depth mode scanOrder selection).isOk =
          acceptsNode schema table depth mode selection := by
      cases selection with
      | mk alias name arguments conds order limit offset children =>
        have ih := fun t d m os => resolveNodes_accepts schema t d m os children
        have hs := fun t b a => resolveScan_accepts schema t b a conds order limit offset
        simp only [resolveNode, acceptsNode]
        repeat' split
        all_goals simp_all [Except.isOk, Except.toBool, Bool.and_eq_true]
        all_goals grind only [Except.toBool, Option.isSome]
    termination_by sizeOf selection
    theorem resolveNodes_accepts (schema : Schema) (table : Table) (depth : Nat) (mode : Mode)
        (scanOrder : List (String × Direction)) (selections : List Selection) :
        (resolveNodes schema table depth mode scanOrder selections).isOk =
          acceptsNodes schema table depth mode selections := by
      cases selections with
      | nil => simp [resolveNodes, acceptsNodes, Except.isOk, Except.toBool]
      | cons s ss =>
        have hn := resolveNode_accepts schema table depth mode scanOrder s
        have hns := resolveNodes_accepts schema table depth mode scanOrder ss
        simp only [resolveNodes, acceptsNodes]
        repeat' split
        all_goals simp_all [Except.isOk, Except.toBool]
    termination_by sizeOf selections
    end

    theorem resolveSelection_accepts (schema : Schema) (root : Selection) :
        (resolveSelection schema root).isOk = acceptsSelection schema root := by
      have hs := fun t b a => resolveScan_accepts schema t b a root.conds root.order root.limit root.offset
      have hn := fun t m os => resolveNodes_accepts schema t 0 m os root.children
      simp only [resolveSelection, acceptsSelection]
      repeat' split
      all_goals simp_all [Except.isOk, Except.toBool, relationMode]
      all_goals grind only [Except.toBool, Option.isSome]

    theorem resolveSelection_kind (schema : Schema) (root : Selection) :
        match resolveSelection schema root with
        | .ok query =>
          ∃ field, schema.roots.find? (fun f => f.field = root.name) = some field ∧
            query.kind = match field.kind with
              | .list => Kind.array
              | .aggregate => Kind.aggregate
              | .single => Kind.object
        | .error _ => True := by
      cases h : resolveSelection schema root with
      | error _ => trivial
      | ok query =>
        simp only [resolveSelection] at h
        repeat' first | cases h | split at h
        rename_i field hfield _ table htable _ _ scan hscan _ children hchildren
        exact ⟨field, hfield, rfl⟩

    theorem runSelection_accepts (schema : Schema) (root : Selection) :
        (runSelection schema root).isOk = acceptsSelection schema root := by
      have h := resolveSelection_accepts schema root
      simp only [runSelection]
      split <;> simp_all [Except.isOk, Except.toBool]
    theorem resolveSelection_ok_iff (schema : Schema) (root : Selection) :
        (∃ query, resolveSelection schema root = .ok query) ↔ acceptsSelection schema root = true := by
      rw [← resolveSelection_accepts]
      cases resolveSelection schema root <;> simp [Except.isOk, Except.toBool]

    def findPermission (schema : Schema) (role target : String) : Option Permission :=
      schema.permissions.find? fun p => p.role == role && p.target == target

    def tableVisible (schema : Schema) (role target : String) : Bool :=
      role == "admin" || (findPermission schema role target).isSome

    def aggregateVisible (schema : Schema) (role target : String) : Bool :=
      role == "admin" || ((findPermission schema role target).map (·.aggregations)).getD false

    def visibleSchema (schema : Schema) (role : String) : Schema :=
      if role == "admin" then schema else
      { schema with
        tables := schema.tables.filterMap fun t =>
          (findPermission schema role t.name).map fun p => { t with
            columns := t.columns.filter fun c => p.columns.contains c.field
            relations := t.relations.filter fun r => tableVisible schema role r.target &&
              (r.kind != .aggregate || aggregateVisible schema role r.target) }
        roots := schema.roots.filter fun r => tableVisible schema role r.target &&
          (r.kind != .aggregate || aggregateVisible schema role r.target) }

    def bindOperand (session : Session) : Operand → Except Error Value
      | .literal value => .ok value
      | .session name => match session.variables.find? (·.1 == name) with
        | some (_, value) => .ok value
        | none => .error (.missingSession name)

    def bindOperands (session : Session) : List Operand → Except Error (List Value)
      | [] => .ok []
      | v :: vs => do return (← bindOperand session v) :: (← bindOperands session vs)

    mutual
    def bindExpression (session : Session) (depth : Nat) (e : Expression String Operand) :
        Except Error (Expression String Value) :=
      if maxFilterDepth < depth then .error .tooDeep else
      match e with
      | .compare field op value => (bindOperand session value).map (.compare field op)
      | .member field neg values =>
        if maxInValues < values.length then .error .invalidFilter
        else (bindOperands session values).map (.member field neg)
      | .isNull field value => .ok (.isNull field value)
      | .and es =>
        if maxFields < es.length then .error .invalidFilter
        else (bindExpressions session (depth + 1) es).map .and
      | .or es =>
        if maxFields < es.length then .error .invalidFilter
        else (bindExpressions session (depth + 1) es).map .or
      | .not e => (bindExpression session (depth + 1) e).map .not
      | .relation ref e => (bindExpression session (depth + 1) e).map (.relation ref)
    def bindExpressions (session : Session) (depth : Nat) : List (Expression String Operand) →
        Except Error (List (Expression String Value))
      | [] => .ok []
      | e :: es => do return (← bindExpression session depth e) :: (← bindExpressions session depth es)
    end

    def roleCondition (schema : Schema) (session : Session) (name : String) : Except Error Predicate := do
      let table ← match findTable schema name with
        | some table => .ok table
        | none => .error (.unknownType name)
      let permission ← match findPermission schema session.role name with
        | some permission => .ok permission
        | none => .error (.unknownType name)
      let input ← bindExpression session 0 permission.conds
      resolveExpression schema table 0 input

    mutual
    def predicateEq : Predicate → Predicate → Bool
      | .compare f op v, .compare g oq w => f == g && op == oq && v == w
      | .member f n vs, .member g m ws => f == g && n == m && vs == ws
      | .isNull f b, .isNull g c => f == g && b == c
      | .and es, .and fs | .or es, .or fs => predicatesEq es fs
      | .not e, .not f => predicateEq e f
      | .exists (.mk name src e os l o) ps cs, .exists (.mk name' src' f os' l' o') ps' cs' =>
        name == name' && src == src' && predicateEq e f && os == os' && l == l' && o == o' && ps == ps' && cs == cs'
      | _, _ => false
    def predicatesEq : List Predicate → List Predicate → Bool
      | [], [] => true
      | e :: es, f :: fs => predicateEq e f && predicatesEq es fs
      | _, _ => false
    end

    mutual
    theorem predicateEq_iff (e f : Predicate) : predicateEq e f = true ↔ e = f := by
      cases e <;> cases f
      all_goals try (rename_i s ps cs t qs ds; cases s; cases t)
      all_goals simp [predicateEq, predicateEq_iff, predicatesEq_iff, and_assoc]
    theorem predicatesEq_iff (es fs : List Predicate) : predicatesEq es fs = true ↔ es = fs := by
      cases es <;> cases fs <;> simp [predicatesEq, predicateEq_iff, predicatesEq_iff]
    end

    def hasConjunct (condition expression : Predicate) : Bool :=
      predicateEq expression condition || match expression with
        | .and es => es.any fun e => predicateEq e condition
        | _ => false

    def scanPermitted (schema : Schema) (session : Session) (scan : Scan) : Bool :=
      match findTable schema scan.name with
      | none => false
      | some table => sourceDeclared schema table scan.source &&
        (session.role == "admin" || match roleCondition schema session scan.name with
          | .error _ => false
          | .ok condition => hasConjunct condition scan.conds)

    mutual
    def predicateScans : Predicate → List Scan
      | .compare _ _ _ | .member _ _ _ | .isNull _ _ => []
      | .and es | .or es => predicatesScans es
      | .not e => predicateScans e
      | .exists (.mk name src e os l o) _ _ => .mk name src e os l o :: predicateScans e
    def predicatesScans : List Predicate → List Scan
      | [] => []
      | e :: es => predicateScans e ++ predicatesScans es
    end

    def scanTree (scan : Scan) : List Scan := scan :: predicateScans scan.conds

    def allScans (query : Query) : List Scan := (queryScans query).flatMap scanTree

    def columnPermitted (schema : Schema) (session : Session) (name column : String) : Bool :=
      match findTable (visibleSchema schema session.role) name with
      | none => false
      | some table => table.columns.any (·.column == column)

    mutual
    def predicateReads (name : String) : Predicate → List (String × String)
      | .compare field _ _ | .member field _ _ | .isNull field _ => [(name, field)]
      | .and es | .or es => predicatesReads name es
      | .not e => predicateReads name e
      | .exists scan _ _ => scanReads scan
    def predicatesReads (name : String) : List Predicate → List (String × String)
      | [] => []
      | e :: es => predicateReads name e ++ predicatesReads name es
    def scanReads : Scan → List (String × String)
      | .mk name _ (.and [user, _]) order _ _ =>
        predicateReads name user ++ order.map (fun o => (name, o.1))
      | .mk name _ e order _ _ => predicateReads name e ++ order.map (fun o => (name, o.1))
    end

    def leafReads (name : String) : Leaf → List (String × String)
      | .column c | .metric _ c => [(name, c)]
      | _ => []

    mutual
    def nodeReads (name : String) : Node → List (String × String)
      | .column _ leaf => leafReads name leaf
      | .group _ children => nodesReads name children
      | .nodes _ order _ children => order.map (fun o => (name, o.1)) ++ nodesReads name children
      | .relation _ _ scan _ _ children => scanReads scan ++ nodesReads scan.name children
    def nodesReads (name : String) : List Node → List (String × String)
      | [] => []
      | n :: ns => nodeReads name n ++ nodesReads name ns
    end

    def queryReads (query : Query) : List (String × String) :=
      scanReads query.scan ++ nodesReads query.scan.name query.children

    def queryPermitted (schema : Schema) (session : Session) (query : Query) : Bool :=
      (allScans query).all (scanPermitted schema session) &&
        (queryReads query).all (fun c => columnPermitted schema session c.1 c.2)

    def appendCondition (scan : Scan) (condition : Predicate) : Scan :=
      ⟨scan.name, scan.source, .and [scan.conds, condition], scan.order, scan.limit, scan.offset⟩

    theorem appendCondition_exact (scan : Scan) (condition : Predicate) :
        appendCondition scan condition =
          .mk scan.name scan.source (.and [scan.conds, condition]) scan.order scan.limit scan.offset := by
      rfl

    def addPermission (schema : Schema) (session : Session) (scan : Scan) : Except Error Scan := do
      let condition ← roleCondition schema session scan.name
      return appendCondition scan condition

    def permissionLimit (schema : Schema) (session : Session) (name : String) : Option Nat :=
      (findPermission schema session.role name).bind (·.limit)

    def capLimit (cap limit : Option Nat) : Option Nat :=
      match cap with
      | none => limit
      | some c => some (match limit with
        | none => c
        | some l => min l c)

    def limitScan (cap : Option Nat) (scan : Scan) : Scan :=
      .mk scan.name scan.source scan.conds scan.order (capLimit cap scan.limit) scan.offset

    def limitNodes (cap : Option Nat) : Node → Node
      | .nodes alias order limit children => .nodes alias order (capLimit cap limit) children
      | node => node

    def listScan (kind : Kind) (cap : Option Nat) (scan : Scan) : Scan :=
      if kind = .array then limitScan cap scan else scan

    def listChildren (kind : Kind) (cap : Option Nat) (children : List Node) : List Node :=
      if kind = .aggregate then children.map (limitNodes cap) else children

    theorem capLimit_cap (cap limit : Option Nat) :
        ∀ c, cap = some c → ∃ n, capLimit cap limit = some n ∧ n ≤ c := by
      intro c hc
      subst hc
      cases limit <;> simp [capLimit, Nat.min_le_right]

    theorem capLimit_user (cap limit : Option Nat) :
        ∀ l, limit = some l → ∃ n, capLimit cap limit = some n ∧ n ≤ l := by
      intro l hl
      subst hl
      cases cap <;> simp [capLimit, Nat.min_le_left]

    theorem capLimit_choice (cap limit : Option Nat) :
        capLimit cap limit = limit ∨ capLimit cap limit = cap := by
      cases cap <;> cases limit <;> simp [capLimit] <;> omega

    theorem limitScan_exact (cap : Option Nat) (scan : Scan) :
        limitScan cap scan = .mk scan.name scan.source scan.conds scan.order (capLimit cap scan.limit) scan.offset := rfl

    theorem listScan_array (cap : Option Nat) (scan : Scan) : listScan .array cap scan = limitScan cap scan := rfl

    theorem listScan_other (kind : Kind) (cap : Option Nat) (scan : Scan) (h : kind ≠ .array) :
        listScan kind cap scan = scan := by
      simp [listScan, h]

    def nodesLimit : Node → Option (Option Nat)
      | .nodes _ _ limit _ => some limit
      | _ => none

    theorem limitNodes_limit (cap : Option Nat) (node : Node) :
        nodesLimit (limitNodes cap node) = (nodesLimit node).map (capLimit cap) := by
      cases node <;> rfl

    theorem listChildren_limits (cap : Option Nat) (children : List Node) :
        (listChildren .aggregate cap children).map nodesLimit = children.map fun n => (nodesLimit n).map (capLimit cap) := by
      simp [listChildren, limitNodes_limit]

    theorem listChildren_other (kind : Kind) (cap : Option Nat) (children : List Node) (h : kind ≠ .aggregate) :
        listChildren kind cap children = children := by
      simp [listChildren, h]

    theorem listScan_values (kind : Kind) (cap : Option Nat) (scan : Scan) :
        scanValues (listScan kind cap scan) = scanValues scan := by
      unfold listScan
      split <;> rfl

    theorem listChildren_values (kind : Kind) (cap : Option Nat) (children : List Node) :
        nodesValues (listChildren kind cap children) = nodesValues children := by
      unfold listChildren
      split
      · induction children with
        | nil => rfl
        | cons n ns ih =>
          cases n <;> simp only [List.map_cons, nodesValues, ih] <;> rfl
      · rfl

    mutual
    def guardPredicate (schema : Schema) (session : Session) : Predicate → Except Error Predicate
      | .compare f op v => .ok (.compare f op v)
      | .member f n vs => .ok (.member f n vs)
      | .isNull f b => .ok (.isNull f b)
      | .and es => (guardPredicates schema session es).map .and
      | .or es => (guardPredicates schema session es).map .or
      | .not e => (guardPredicate schema session e).map .not
      | .exists scan ps cs => (guardScan schema session scan).map fun s => .exists s ps cs
    def guardPredicates (schema : Schema) (session : Session) : List Predicate → Except Error (List Predicate)
      | [] => .ok []
      | e :: es => do return (← guardPredicate schema session e) :: (← guardPredicates schema session es)
    def guardScan (schema : Schema) (session : Session) : Scan → Except Error Scan
      | .mk name src e os l o => do
        let e ← guardPredicate schema session e
        addPermission schema session ⟨name, src, e, os, l, o⟩
    end

    mutual
    def guardNode (schema : Schema) (session : Session) : Node → Except Error Node
      | .column a c => .ok (.column a c)
      | .group a ns => (guardNodes schema session ns).map (.group a)
      | .nodes a os l ns => (guardNodes schema session ns).map (.nodes a os l)
      | .relation a k s ps cs ns => do
        let cap := permissionLimit schema session s.name
        let s ← guardScan schema session s
        let ns ← guardNodes schema session ns
        return .relation a k (listScan k cap s) ps cs (listChildren k cap ns)
    def guardNodes (schema : Schema) (session : Session) : List Node → Except Error (List Node)
      | [] => .ok []
      | n :: ns => do return (← guardNode schema session n) :: (← guardNodes schema session ns)
    end

    def guardQuery (schema : Schema) (session : Session) (query : Query) : Except Error Query := do
      let cap := permissionLimit schema session query.scan.name
      let scan ← guardScan schema session query.scan
      let children ← guardNodes schema session query.children
      return { query with scan := listScan query.kind cap scan, children := listChildren query.kind cap children }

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

    def withinLimit (cap limit : Option Nat) : Bool :=
      match cap with
      | none => true
      | some c => limit.any (· ≤ c)

    def queryLimited (schema : Schema) (session : Session) (query : Query) : Bool :=
      session.role == "admin" ||
        (queryLimits query).all fun site => withinLimit (permissionLimit schema session site.1) site.2

    def resolve (schema : Schema) (session : Session) (root : Selection) : Except Error Query := do
      let query ← resolveSelection (visibleSchema schema session.role) root
      let query ← if session.role == "admin" then .ok query else guardQuery schema session query
      if queryPermitted schema session query && queryLimited schema session query then return query
      else .error (.invalidPermission root.name)

    def run (schema : Schema) (session : Session) (root : Selection) : Except Error Compiled :=
      (resolve schema session root).map compile

    theorem addPermission_condition (schema : Schema) (session : Session) (scan : Scan) :
        addPermission schema session scan = (roleCondition schema session scan.name).map
          (fun condition => .mk scan.name scan.source (.and [scan.conds, condition]) scan.order scan.limit scan.offset) := by
      simp only [addPermission]
      cases roleCondition schema session scan.name <;> rfl

    theorem resolve_permissions (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) :
        (allScans query).all (scanPermitted schema session) = true ∧
          (queryReads query).all (fun c => columnPermitted schema session c.1 c.2) = true := by
      simp only [resolve, bind, Except.bind] at h
      repeat' first | split at h | cases h
      all_goals simp_all [queryPermitted]
    theorem resolve_limits (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
        ∀ site ∈ queryLimits query, ∀ permission, findPermission schema session.role site.1 = some permission →
          ∀ cap, permission.limit = some cap → ∃ n, site.2 = some n ∧ n ≤ cap := by
      have limited : queryLimited schema session query = true := by
        simp only [resolve, bind, Except.bind] at h
        repeat' first | split at h | cases h
        all_goals simp_all
      intro site member permission found cap capped
      simp only [queryLimited, Bool.or_eq_true, beq_iff_eq, role, false_or, List.all_eq_true] at limited
      have hw := limited site member
      simp only [withinLimit, permissionLimit, found, Option.bind_some, capped] at hw
      cases hl : site.2 with
      | none => simp [hl] at hw
      | some n => exact ⟨n, rfl, by simpa [hl] using hw⟩

    theorem hasConjunct_iff (condition expression : Predicate) :
        hasConjunct condition expression = true ↔
          expression = condition ∨ ∃ es, expression = .and es ∧ condition ∈ es := by
      cases expression <;> simp [hasConjunct, predicateEq_iff]

    theorem scanPermitted_condition (schema : Schema) (session : Session) (scan : Scan)
        (h : scanPermitted schema session scan = true) (role : session.role ≠ "admin") :
        ∃ condition, roleCondition schema session scan.name = .ok condition ∧
          (scan.conds = condition ∨ ∃ es, scan.conds = .and es ∧ condition ∈ es) := by
      simp only [scanPermitted] at h
      split at h
      · cases h
      · simp only [Bool.and_eq_true, Bool.or_eq_true, beq_iff_eq] at h
        rcases h.2 with hr | hc
        · exact False.elim (role hr)
        · split at hc
          · cases hc
          · exact ⟨_, by assumption, (hasConjunct_iff _ _).mp hc⟩

    theorem resolve_scan_conditions (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
        ∀ scan ∈ allScans query, ∃ condition,
          roleCondition schema session scan.name = .ok condition ∧
          (scan.conds = condition ∨ ∃ es, scan.conds = .and es ∧ condition ∈ es) := by
      intro scan member
      exact scanPermitted_condition schema session scan
        (List.all_eq_true.mp (resolve_permissions schema session root query h).1 scan member) role

    theorem resolve_columns_checked (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) (_role : session.role ≠ "admin") :
        ∀ read ∈ queryReads query, columnPermitted schema session read.1 read.2 = true := by
      exact List.all_eq_true.mp (resolve_permissions schema session root query h).2

    theorem resolve_tables_checked (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
        ∀ scan ∈ allScans query, (findPermission schema session.role scan.name).isSome = true := by
      intro scan member
      obtain ⟨condition, hc, _⟩ := resolve_scan_conditions schema session root query h role scan member
      simp only [roleCondition, bind, Except.bind] at hc
      repeat' first | split at hc | cases hc
      all_goals simp_all
    def roleValues (schema : Schema) (session : Session) (name : String) : List Value :=
      match roleCondition schema session name with
      | .ok condition => predicateValues condition
      | .error _ => []

    mutual
    def guardedPredicateValues (schema : Schema) (session : Session) : Predicate → List Value
      | .compare _ _ v => [v]
      | .member _ _ vs => vs
      | .isNull _ _ => []
      | .and es | .or es => guardedPredicatesValues schema session es
      | .not e => guardedPredicateValues schema session e
      | .exists scan _ _ => guardedScanValues schema session scan
    def guardedPredicatesValues (schema : Schema) (session : Session) : List Predicate → List Value
      | [] => []
      | e :: es => guardedPredicateValues schema session e ++ guardedPredicatesValues schema session es
    def guardedScanValues (schema : Schema) (session : Session) : Scan → List Value
      | .mk name src e _ _ _ => sourceValues src ++ guardedPredicateValues schema session e ++ roleValues schema session name
    end

    mutual
    def guardedNodeValues (schema : Schema) (session : Session) : Node → List Value
      | .column _ _ => []
      | .group _ ns | .nodes _ _ _ ns => guardedNodesValues schema session ns
      | .relation _ _ scan _ _ ns => guardedScanValues schema session scan ++ guardedNodesValues schema session ns
    def guardedNodesValues (schema : Schema) (session : Session) : List Node → List Value
      | [] => []
      | n :: ns => guardedNodeValues schema session n ++ guardedNodesValues schema session ns
    end

    def guardedQueryValues (schema : Schema) (session : Session) (query : Query) : List Value :=
      guardedScanValues schema session query.scan ++ guardedNodesValues schema session query.children

    def documentValues (schema : Schema) (session : Session) (root : Selection) : List Value :=
      if session.role == "admin" then rootValues schema root ++ selectionValues root else
      match resolveSelection (visibleSchema schema session.role) root with
      | .ok query => guardedQueryValues schema session query
      | .error _ => []

    theorem addPermission_values (schema : Schema) (session : Session) (scan out : Scan)
        (h : addPermission schema session scan = .ok out) :
        scanValues out = scanValues scan ++ roleValues schema session scan.name := by
      simp only [addPermission, bind, Except.bind] at h
      split at h
      · cases h
      · cases h
        simp_all [appendCondition, scanValues, Scan.source, Scan.conds, roleValues, predicateValues, predicatesValues]

    mutual
    theorem guardPredicate_values (schema : Schema) (session : Session) (e out : Predicate)
        (h : guardPredicate schema session e = .ok out) :
        predicateValues out = guardedPredicateValues schema session e := by
      cases e <;> simp only [guardPredicate, Except.map] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [predicateValues, guardedPredicateValues]
      all_goals try change scanValues _ = guardedScanValues _ _ _
      all_goals first
        | rfl
        | exact guardPredicates_values _ _ _ _ (by assumption)
        | exact guardPredicate_values _ _ _ _ (by assumption)
        | (rename_i scan ps cs out heq; cases out; exact guardScan_values _ _ _ _ heq)
    theorem guardPredicates_values (schema : Schema) (session : Session) (es out : List Predicate)
        (h : guardPredicates schema session es = .ok out) :
        predicatesValues out = guardedPredicatesValues schema session es := by
      cases es <;> simp only [guardPredicates, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [predicatesValues, guardedPredicatesValues]
      all_goals first
        | rfl
        | rw [guardPredicate_values _ _ _ _ (by assumption), guardPredicates_values _ _ _ _ (by assumption)]
    theorem guardScan_values (schema : Schema) (session : Session) (scan out : Scan)
        (h : guardScan schema session scan = .ok out) :
        scanValues out = guardedScanValues schema session scan := by
      cases scan
      simp only [guardScan, bind, Except.bind] at h
      split at h
      · cases h
      · rw [addPermission_values _ _ _ _ h]
        simp only [scanValues, Scan.source, Scan.conds, Scan.name, guardedScanValues]
        rw [guardPredicate_values _ _ _ _ (by assumption)]
    end

    mutual
    theorem guardNode_values (schema : Schema) (session : Session) (n out : Node)
        (h : guardNode schema session n = .ok out) :
        nodeValues out = guardedNodeValues schema session n := by
      cases n <;> simp only [guardNode, Except.map, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [nodeValues, guardedNodeValues]
      all_goals first
        | rfl
        | rw [listScan_values, listChildren_values, guardScan_values _ _ _ _ (by assumption), guardNodes_values _ _ _ _ (by assumption)]
        | exact guardNodes_values _ _ _ _ (by assumption)
        | rw [guardScan_values _ _ _ _ (by assumption), guardNodes_values _ _ _ _ (by assumption)]
    theorem guardNodes_values (schema : Schema) (session : Session) (ns out : List Node)
        (h : guardNodes schema session ns = .ok out) :
        nodesValues out = guardedNodesValues schema session ns := by
      cases ns <;> simp only [guardNodes, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [nodesValues, guardedNodesValues]
      all_goals first
        | rfl
        | rw [guardNode_values _ _ _ _ (by assumption), guardNodes_values _ _ _ _ (by assumption)]
    end

    theorem guardQuery_values (schema : Schema) (session : Session) (query out : Query)
        (h : guardQuery schema session query = .ok out) :
        queryValues out = guardedQueryValues schema session query := by
      simp only [guardQuery, bind, Except.bind, pure, Except.pure] at h
      repeat' first | split at h | cases h
      simp only [queryValues, guardedQueryValues]
      rw [listScan_values, listChildren_values, guardScan_values _ _ _ _ (by assumption), guardNodes_values _ _ _ _ (by assumption)]

    theorem resolve_values (schema : Schema) (session : Session) (root : Selection) :
        match resolve schema session root with
        | .ok query => queryValues query = documentValues schema session root
        | .error _ => True := by
      split
      · rename_i query h
        simp only [resolve, bind, Except.bind] at h
        repeat' first | split at h | cases h
        all_goals simp only [documentValues]
        all_goals split
        all_goals first
          | (have hv := resolveSelection_values schema root
             have hs : visibleSchema schema "admin" = schema := by simp [visibleSchema]
             simp_all
             done)
          | (simp_all <;> exact guardQuery_values _ _ _ _ (by assumption))
      · trivial

    theorem run_params (schema : Schema) (session : Session) (root : Selection) :
        match run schema session root with
        | .ok compiled => compiled.params = documentValues schema session root
        | .error _ => True := by
      have h := resolve_values schema session root
      simp only [run]
      split at h
      · rename_i query hq
        simp [hq, Except.map, compile_params, h]
      · rename_i e hq
        simp [hq, Except.map]

    theorem sourceFits_iff (table : Table) (body : Body) (source : Source) :
        sourceFits table body source = true ↔
          (body = .relation ∧ source = .table table.schema table.table) ∨
            (body ≠ .relation ∧ (sourceToks source).map eraseTok = templateToks body) := by
      cases body <;> cases source <;>
        simp [sourceFits, sourceToks, templateToks, callToks, lift, eraseTok, and_comm]

    theorem resolve_declared (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) :
        ∀ scan ∈ allScans query, ∃ table ∈ schema.tables, table.name = scan.name ∧
          ∃ body ∈ tableBodies schema table,
            ((body = .relation ∧ scan.source = .table table.schema table.table) ∨
              (body ≠ .relation ∧ (sourceToks scan.source).map eraseTok = templateToks body)) := by
      intro scan member
      have permitted := List.all_eq_true.mp (resolve_permissions schema session root query h).1 scan member
      simp only [scanPermitted] at permitted
      split at permitted
      · cases permitted
      · rename_i table found
        have mem := List.mem_of_find?_eq_some found
        have name := List.find?_some found
        simp only [Bool.and_eq_true, sourceDeclared, List.any_eq_true] at permitted
        obtain ⟨body, member, fits⟩ := permitted.1
        exact ⟨table, mem, by simpa using name, body, member, (sourceFits_iff table body scan.source).mp fits⟩

    theorem columnPermitted_origin (schema : Schema) (session : Session) (name column : String)
        (h : columnPermitted schema session name column = true) (role : session.role ≠ "admin") :
        ∃ table ∈ schema.tables, table.name = name ∧
          ∃ permission ∈ schema.permissions, permission.role = session.role ∧ permission.target = name ∧
            ∃ field ∈ table.columns, field.field ∈ permission.columns ∧ field.column = column := by
      simp only [columnPermitted] at h
      split at h
      · cases h
      · rename_i visible found
        have member := List.mem_of_find?_eq_some found
        have named := List.find?_some found
        simp only [visibleSchema, beq_iff_eq, role, ite_false] at member
        obtain ⟨table, tableMember, mapped⟩ := List.mem_filterMap.mp member
        cases granted : findPermission schema session.role table.name with
        | none => simp [granted] at mapped
        | some permission =>
          simp only [granted, Option.map_some, Option.some.injEq] at mapped
          cases mapped
          have grantMember := List.mem_of_find?_eq_some granted
          have grantNames := List.find?_some granted
          simp only [Bool.and_eq_true, beq_iff_eq] at grantNames
          obtain ⟨field, fieldMember, columnName⟩ := List.any_eq_true.mp h
          simp only [List.mem_filter, List.contains_iff_mem, beq_iff_eq] at fieldMember columnName
          exact ⟨table, tableMember, by simpa using named, permission, grantMember, grantNames.1,
            by simpa using grantNames.2.trans (by simpa using named), field, fieldMember.1, fieldMember.2, columnName⟩

    theorem resolve_columns (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
        ∀ read ∈ queryReads query, ∃ table ∈ schema.tables, table.name = read.1 ∧
          ∃ permission ∈ schema.permissions, permission.role = session.role ∧ permission.target = read.1 ∧
            ∃ field ∈ table.columns, field.field ∈ permission.columns ∧ field.column = read.2 := by
      intro read member
      exact columnPermitted_origin schema session read.1 read.2
        (resolve_columns_checked schema session root query h role read member) role

    theorem resolve_tables (schema : Schema) (session : Session) (root : Selection)
        (query : Query) (h : resolve schema session root = .ok query) (role : session.role ≠ "admin") :
        ∀ scan ∈ allScans query, ∃ permission ∈ schema.permissions,
          permission.role = session.role ∧ permission.target = scan.name := by
      intro scan member
      have granted := resolve_tables_checked schema session root query h role scan member
      cases found : findPermission schema session.role scan.name with
      | none => simp [found] at granted
      | some permission =>
        have names := List.find?_some found
        exact ⟨permission, List.mem_of_find?_eq_some found, by simpa [Bool.and_eq_true] using names⟩
    mutual
    def predicateColumns (name : String) : Predicate → List (String × String)
      | .compare field _ _ | .member field _ _ | .isNull field _ => [(name, field)]
      | .and es | .or es => predicatesColumns name es
      | .not e => predicateColumns name e
      | .exists scan _ _ => scanColumns scan
    def predicatesColumns (name : String) : List Predicate → List (String × String)
      | [] => []
      | e :: es => predicateColumns name e ++ predicatesColumns name es
    def scanColumns : Scan → List (String × String)
      | .mk name _ e order _ _ => predicateColumns name e ++ order.map (fun o => (name, o.1))
    end

    mutual
    def nodeColumns (name : String) : Node → List (String × String)
      | .column _ leaf => leafReads name leaf
      | .group _ children => nodesColumns name children
      | .nodes _ order _ children => order.map (fun o => (name, o.1)) ++ nodesColumns name children
      | .relation _ _ scan _ _ children => scanColumns scan ++ nodesColumns scan.name children
    def nodesColumns (name : String) : List Node → List (String × String)
      | [] => []
      | n :: ns => nodeColumns name n ++ nodesColumns name ns
    end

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

    def yields (result : Except Error α) (accepted : α → Bool) : Bool :=
      match result with
      | .ok value => accepted value
      | .error _ => false

    theorem yields_map (result : Except Error α) (f : α → β) (accepted : β → Bool) :
        yields (result.map f) accepted = yields result (fun value => accepted (f value)) := by
      cases result <;> rfl

    theorem yields_pair (first : Except Error α) (second : Except Error β) (f : α → β → γ)
        (accepted : γ → Bool) (p : α → Bool) (q : β → Bool)
        (h : ∀ a b, accepted (f a b) = (p a && q b)) :
        yields (do return f (← first) (← second)) accepted = (yields first p && yields second q) := by
      cases first <;> cases second <;> simp [yields, bind, Except.bind, pure, Except.pure, h]

    theorem addPermission_accepts (schema : Schema) (session : Session) (scan : Scan) :
        yields (addPermission schema session scan) (fun out => (scanTree out).all (scanPermitted schema session)) =
          (scanAuthorized schema session scan && (predicateScans scan.conds).all (scanPermitted schema session)) := by
      obtain ⟨name, source, conds, order, limit, offset⟩ := scan
      simp only [addPermission_condition, scanAuthorized, Scan.name, Scan.source, Scan.conds]
      cases hc : roleCondition schema session name with
      | error => simp [Except.map, yields]
      | ok condition =>
        have hj : hasConjunct condition (.and [conds, condition]) = true := by simp [hasConjunct_iff]
        have hp : scanPermitted schema session (.mk name source (.and [conds, condition]) order limit offset) =
            (findTable schema name).any (fun table => sourceDeclared schema table source) := by
          simp only [scanPermitted, Scan.name, Scan.source, Scan.conds, hc, hj]
          cases findTable schema name <;> simp
        simp only [Except.map, yields, scanTree, Scan.conds, Scan.order, Scan.limit, Scan.offset, List.all_cons, hp, predicateScans, predicatesScans,
          List.all_append, List.append_nil]
        ac_rfl

    mutual
    theorem guardPredicate_accepts (schema : Schema) (session : Session) (role : session.role ≠ "admin") (e : Predicate) :
        yields (guardPredicate schema session e) (fun out => (predicateScans out).all (scanPermitted schema session)) =
          (predicateScans e).all (scanAuthorized schema session) := by
      cases e with
      | compare | member | isNull => rfl
      | and es | or es =>
        simp only [guardPredicate, yields_map, predicateScans]
        exact guardPredicates_accepts schema session role es
      | not e =>
        simp only [guardPredicate, yields_map, predicateScans]
        exact guardPredicate_accepts schema session role e
      | «exists» scan ps cs =>
        obtain ⟨name, source, conds, order, limit, offset⟩ := scan
        have ih := guardScan_accepts schema session role ⟨name, source, conds, order, limit, offset⟩
        simp only [guardPredicate, yields_map]
        rw [show predicateScans (.exists (.mk name source conds order limit offset) ps cs) =
          scanTree (.mk name source conds order limit offset) from rfl, ← ih]
        congr 1
        funext out
        cases out
        rfl
    theorem guardPredicates_accepts (schema : Schema) (session : Session) (role : session.role ≠ "admin") (es : List Predicate) :
        yields (guardPredicates schema session es) (fun out => (predicatesScans out).all (scanPermitted schema session)) =
          (predicatesScans es).all (scanAuthorized schema session) := by
      cases es with
      | nil => rfl
      | cons e es =>
        simp only [guardPredicates, predicatesScans, List.all_append]
        rw [← guardPredicate_accepts schema session role e, ← guardPredicates_accepts schema session role es]
        exact yields_pair _ _ _ _ _ _ (fun a b => by simp [predicatesScans])
    theorem guardScan_accepts (schema : Schema) (session : Session) (role : session.role ≠ "admin") (scan : Scan) :
        yields (guardScan schema session scan) (fun out => (scanTree out).all (scanPermitted schema session)) =
          (scanTree scan).all (scanAuthorized schema session) := by
      obtain ⟨name, source, conds, order, limit, offset⟩ := scan
      have ih := guardPredicate_accepts schema session role conds
      simp only [guardScan, scanTree, Scan.conds, List.all_cons]
      rw [← ih]
      cases guardPredicate schema session conds with
      | error => simp [bind, Except.bind, yields]
      | ok out => exact addPermission_accepts schema session ⟨name, source, out, order, limit, offset⟩
    end

    theorem listScan_tree (kind : Kind) (cap : Option Nat) (schema : Schema) (session : Session) (scan : Scan) :
        (scanTree (listScan kind cap scan)).all (scanPermitted schema session) =
          (scanTree scan).all (scanPermitted schema session) := by
      unfold listScan
      split <;> rfl

    theorem listChildren_scans (kind : Kind) (cap : Option Nat) (children : List Node) :
        nodesScans (listChildren kind cap children) = nodesScans children := by
      unfold listChildren
      split
      . induction children with
        | nil => rfl
        | cons n ns ih => cases n <;> simp only [List.map_cons, nodesScans, ih] <;> rfl
      . rfl

    mutual
    theorem guardNode_accepts (schema : Schema) (session : Session) (role : session.role ≠ "admin") (n : Node) :
        yields (guardNode schema session n) (fun out => ((nodeScans out).flatMap scanTree).all (scanPermitted schema session)) =
          ((nodeScans n).flatMap scanTree).all (scanAuthorized schema session) := by
      cases n with
      | column => rfl
      | group _ ns | nodes _ _ _ ns =>
        simp only [guardNode, yields_map, nodeScans]
        exact guardNodes_accepts schema session role ns
      | relation alias kind scan ps cs ns =>
        simp only [guardNode, nodeScans, List.flatMap_cons, List.all_append]
        rw [← guardScan_accepts schema session role scan, ← guardNodes_accepts schema session role ns]
        exact yields_pair _ _ _ _ _ _ (fun a b => by
          simp only [nodeScans, List.flatMap_cons, List.all_append, listScan_tree, listChildren_scans])
    theorem guardNodes_accepts (schema : Schema) (session : Session) (role : session.role ≠ "admin") (ns : List Node) :
        yields (guardNodes schema session ns) (fun out => ((nodesScans out).flatMap scanTree).all (scanPermitted schema session)) =
          ((nodesScans ns).flatMap scanTree).all (scanAuthorized schema session) := by
      cases ns with
      | nil => rfl
      | cons n ns =>
        simp only [guardNodes, nodesScans, List.flatMap_append, List.all_append]
        rw [← guardNode_accepts schema session role n, ← guardNodes_accepts schema session role ns]
        exact yields_pair _ _ _ _ _ _ (fun a b => by simp only [nodesScans, List.flatMap_append, List.all_append])
    end

    theorem guardQuery_accepts (schema : Schema) (session : Session) (role : session.role ≠ "admin") (query : Query) :
        yields (guardQuery schema session query) (fun out => (allScans out).all (scanPermitted schema session)) =
          (allScans query).all (scanAuthorized schema session) := by
      simp only [guardQuery, allScans, queryScans, List.flatMap_cons, List.all_append]
      rw [← guardScan_accepts schema session role query.scan, ← guardNodes_accepts schema session role query.children]
      exact yields_pair _ _ _ _ _ _ (fun a b => by simp only [listScan_tree, listChildren_scans])

    mutual
    theorem guardPredicate_reads (schema : Schema) (session : Session) (name : String) (e out : Predicate)
        (h : guardPredicate schema session e = .ok out) : predicateReads name out = predicateColumns name e := by
      cases e <;> simp only [guardPredicate, Except.map] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [predicateReads, predicateColumns]
      all_goals first
        | exact guardPredicates_reads _ _ _ _ _ (by assumption)
        | exact guardPredicate_reads _ _ _ _ _ (by assumption)
        | exact guardScan_reads _ _ _ _ (by assumption)
    theorem guardPredicates_reads (schema : Schema) (session : Session) (name : String) (es out : List Predicate)
        (h : guardPredicates schema session es = .ok out) : predicatesReads name out = predicatesColumns name es := by
      cases es <;> simp only [guardPredicates, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [predicatesReads, predicatesColumns]
      rw [guardPredicate_reads _ _ _ _ _ (by assumption), guardPredicates_reads _ _ _ _ _ (by assumption)]
    theorem guardScan_reads (schema : Schema) (session : Session) (scan out : Scan)
        (h : guardScan schema session scan = .ok out) : scanReads out = scanColumns scan := by
      obtain ⟨name, source, conds, order, limit, offset⟩ := scan
      simp only [guardScan, addPermission, bind, Except.bind, pure, Except.pure] at h
      repeat' first | split at h | cases h
      simp only [appendCondition, scanReads, scanColumns, Scan.name, Scan.conds, Scan.order]
      rw [guardPredicate_reads _ _ _ _ _ (by assumption)]
    end

    theorem guardScan_name (schema : Schema) (session : Session) (scan out : Scan)
        (h : guardScan schema session scan = .ok out) : out.name = scan.name := by
      obtain ⟨name, source, conds, order, limit, offset⟩ := scan
      simp only [guardScan, addPermission, bind, Except.bind, pure, Except.pure] at h
      repeat' first | split at h | cases h
      rfl

    theorem listScan_name (kind : Kind) (cap : Option Nat) (scan : Scan) : (listScan kind cap scan).name = scan.name := by
      unfold listScan
      split <;> rfl

    theorem listScan_reads (kind : Kind) (cap : Option Nat) (scan : Scan) : scanReads (listScan kind cap scan) = scanReads scan := by
      obtain ⟨name, source, conds, order, limit, offset⟩ := scan
      unfold listScan
      split
      . simp only [limitScan, Scan.name, Scan.source, Scan.conds, Scan.order, Scan.offset]
        cases conds with
        | and es => rcases es with _ | ⟨a, _ | ⟨b, _ | ⟨c, d⟩⟩⟩ <;> simp only [scanReads]
        | _ => simp only [scanReads]
      . rfl

    theorem listChildren_reads (kind : Kind) (cap : Option Nat) (name : String) (children : List Node) :
        nodesReads name (listChildren kind cap children) = nodesReads name children := by
      unfold listChildren
      split
      . induction children with
        | nil => rfl
        | cons n ns ih => cases n <;> simp only [List.map_cons, nodesReads, ih] <;> rfl
      . rfl

    mutual
    theorem guardNode_reads (schema : Schema) (session : Session) (name : String) (n out : Node)
        (h : guardNode schema session n = .ok out) : nodeReads name out = nodeColumns name n := by
      cases n <;> simp only [guardNode, Except.map, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [nodeReads, nodeColumns]
      all_goals first
        | rw [guardNodes_reads _ _ _ _ _ (by assumption)]
        | rw [listScan_reads, listScan_name, listChildren_reads, guardScan_name _ _ _ _ (by assumption),
            guardScan_reads _ _ _ _ (by assumption), guardNodes_reads _ _ _ _ _ (by assumption)]
    theorem guardNodes_reads (schema : Schema) (session : Session) (name : String) (ns out : List Node)
        (h : guardNodes schema session ns = .ok out) : nodesReads name out = nodesColumns name ns := by
      cases ns <;> simp only [guardNodes, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [nodesReads, nodesColumns]
      rw [guardNode_reads _ _ _ _ _ (by assumption), guardNodes_reads _ _ _ _ _ (by assumption)]
    end

    theorem withinLimit_cap (cap limit : Option Nat) : withinLimit cap (capLimit cap limit) = true := by
      cases cap <;> cases limit <;> simp [withinLimit, capLimit, Nat.min_le_right]

    theorem listLimits_within (schema : Schema) (session : Session) (kind : Kind) (scan : Scan) (children : List Node) :
        (listLimits kind (listScan kind (permissionLimit schema session scan.name) scan)
          (listChildren kind (permissionLimit schema session scan.name) children)).all
            (fun site => withinLimit (permissionLimit schema session site.1) site.2) = true := by
      cases kind with
      | object => rfl
      | array => simp [listLimits, listScan, limitScan, Scan.name, Scan.limit, withinLimit_cap]
      | aggregate =>
        simp only [listLimits, listScan, listChildren]
        induction children with
        | nil => rfl
        | cons n ns ih => cases n <;> simp_all [limitNodes, nodesLimit, withinLimit_cap]

    theorem listChildren_nested (kind : Kind) (cap : Option Nat) (children : List Node) :
        nodesLimits (listChildren kind cap children) = nodesLimits children := by
      unfold listChildren
      split
      . induction children with
        | nil => rfl
        | cons n ns ih => cases n <;> simp only [List.map_cons, nodesLimits, ih] <;> rfl
      . rfl

    mutual
    theorem guardNode_limits (schema : Schema) (session : Session) (n out : Node) (h : guardNode schema session n = .ok out) :
        (nodeLimits out).all (fun site => withinLimit (permissionLimit schema session site.1) site.2) = true := by
      cases n <;> simp only [guardNode, Except.map, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      all_goals simp only [nodeLimits]
      all_goals first
        | rfl
        | exact guardNodes_limits _ _ _ _ (by assumption)
        | (rw [List.all_append, listChildren_nested, guardNodes_limits _ _ _ _ (by assumption),
            ← guardScan_name _ _ _ _ (by assumption), listLimits_within]; rfl)
    theorem guardNodes_limits (schema : Schema) (session : Session) (ns out : List Node) (h : guardNodes schema session ns = .ok out) :
        (nodesLimits out).all (fun site => withinLimit (permissionLimit schema session site.1) site.2) = true := by
      cases ns <;> simp only [guardNodes, bind, Except.bind, pure, Except.pure] at h
      all_goals repeat' first | split at h | cases h
      . rfl
      . simp only [nodesLimits]
        rw [List.all_append, guardNode_limits _ _ _ _ (by assumption), guardNodes_limits _ _ _ _ (by assumption)]
        rfl
    end

    theorem guardQuery_valid (schema : Schema) (session : Session) (query out : Query) (h : guardQuery schema session query = .ok out) :
        queryLimited schema session out = true ∧
          queryReads out = scanColumns query.scan ++ nodesColumns query.scan.name query.children := by
      simp only [guardQuery, bind, Except.bind, pure, Except.pure] at h
      repeat' first | split at h | cases h
      constructor
      . simp only [queryLimited, queryLimits]
        rw [List.all_append, listChildren_nested, guardNodes_limits _ _ _ _ (by assumption),
          ← guardScan_name _ _ _ _ (by assumption), listLimits_within]
        simp
      . simp only [queryReads]
        rw [listScan_reads, listScan_name, listChildren_reads, guardScan_name _ _ _ _ (by assumption),
          guardScan_reads _ _ _ _ (by assumption), guardNodes_reads _ _ _ _ _ (by assumption)]

    theorem resolve_accepts (schema : Schema) (session : Session) (root : Selection) :
        (resolve schema session root).isOk =
          yields (resolveSelection (visibleSchema schema session.role) root) (queryAuthorized schema session) := by
      simp only [resolve]
      cases resolveSelection (visibleSchema schema session.role) root with
      | error => rfl
      | ok query =>
        by_cases role : session.role = "admin"
        . simp only [bind, Except.bind, role, beq_self_eq_true, ↓reduceIte, yields, queryAuthorized, queryLimited, Bool.true_or, Bool.and_true]
          split <;> simp_all [Except.isOk, Except.toBool, pure, Except.pure]
        . have accepted := guardQuery_accepts schema session role query
          simp only [bind, Except.bind, yields, queryAuthorized, beq_iff_eq, role, ↓reduceIte] at accepted ⊢
          rw [← accepted]
          cases guarded : guardQuery schema session query with
          | error => rfl
          | ok out =>
            have valid := guardQuery_valid schema session query out guarded
            simp only [queryPermitted, valid.1, valid.2, Bool.and_true]
            split <;> simp_all [Except.isOk, Except.toBool, pure, Except.pure]

    theorem run_accepts (schema : Schema) (session : Session) (root : Selection) :
        (run schema session root).isOk =
          yields (resolveSelection (visibleSchema schema session.role) root) (queryAuthorized schema session) := by
      rw [← resolve_accepts]
      exact success_map _ _

    inductive WriteKind where
      | insert | update | delete
      deriving DecidableEq, Repr

    structure WritePermission where
      target : String
      role : String
      kind : WriteKind
      columns : List String
      conds : Expression String Operand
      check : Expression String Operand
      presets : List (String × Operand)
      deriving Repr

    structure PrimaryKey where
      target : String
      columns : List String
      constraint : String
      deriving DecidableEq, Repr

    structure WriteCatalog where
      permissions : List WritePermission
      keys : List PrimaryKey
      deriving Repr

    structure ConflictInput where
      constraint : String
      columns : List String
      conds : Option (Expression String Value)
      deriving Repr

    structure WriteInput where
      target : String
      conflict : Option ConflictInput
      kind : WriteKind
      single : Bool
      byKey : Bool
      keys : List (String × Value)
      objects : List (List (String × Value))
      sets : List (String × Value)
      increments : List (String × Value)
      conds : Option (Expression String Value)
      children : List Selection
      deriving Repr

    structure Assignment where
      field : String
      column : String
      value : Value
      increment : Bool
      excluded : Bool
      deriving DecidableEq, Repr

    inductive WriteCheck where
      | unchecked
      | abort (condition : Predicate)
      deriving Repr

    inductive WriteOutput where
      | count (alias : String)
      | rows (alias : String) (children : List Node)
      deriving Repr

    structure ConflictPlan where
      constraint : String
      keys : List String
      assignments : List Assignment
      conds : Predicate
      check : WriteCheck
      deriving Repr

    structure WritePlan where
      target : String
      schema : String
      table : String
      defaultColumn : String
      keys : List String
      conflict : Option ConflictPlan
      kind : WriteKind
      single : Bool
      objects : List (List Assignment)
      assignments : List Assignment
      conds : Predicate
      check : WriteCheck
      outputs : List WriteOutput
      deriving Repr

    def findWritePermission (catalog : WriteCatalog) (role target : String) (kind : WriteKind) : Option WritePermission :=
      catalog.permissions.find? fun p => p.role == role && p.target == target && p.kind == kind

    def writeVisible (catalog : WriteCatalog) (role target : String) (kind : WriteKind) : Bool :=
      role == "admin" || (findWritePermission catalog role target kind).isSome

    def writeColumns (plan : WritePlan) : List Assignment := plan.objects.flatten ++ plan.assignments

    def applyWriteCondition (kind : WriteKind) (user condition : Predicate) : Predicate :=
      if kind = .insert then user else .and [user, condition]

    def applyWriteCheck (kind : WriteKind) (check : Predicate) : WriteCheck :=
      if kind = .delete then .unchecked else .abort check

    def applyWritePermission (plan : WritePlan) (condition check : Predicate) : WritePlan :=
      { plan with conds := applyWriteCondition plan.kind plan.conds condition
                  check := applyWriteCheck plan.kind check }

    theorem applyWriteCondition_exact (kind : WriteKind) (user condition : Predicate) :
        applyWriteCondition kind user condition = (if kind = .insert then user else .and [user, condition]) := rfl

    theorem applyWriteCheck_exact (kind : WriteKind) (check : Predicate) :
        applyWriteCheck kind check = (if kind = .delete then .unchecked else .abort check) := rfl

    theorem applyWritePermission_conditions (plan : WritePlan) (condition check : Predicate) :
        (applyWritePermission plan condition check).conds = (if plan.kind = .insert then plan.conds else .and [plan.conds, condition]) ∧
        (applyWritePermission plan condition check).check = (if plan.kind = .delete then .unchecked else .abort check) := by
      constructor <;> rfl

    def resolveAssignments (table : Table) (increment : Bool) : List (String × Value) → Except Error (List Assignment)
      | [] => .ok []
      | (field, value) :: rest => do
        let column ← match findColumn table field with
          | none => .error (.unknownField table.name field)
          | some column => .ok column
        if value != .null && !scalarValid value then .error .invalidFilter else
        return ⟨field, column, value, increment, false⟩ :: (← resolveAssignments table increment rest)

    def bindPresets (session : Session) : List (String × Operand) → Except Error (List (String × Value))
      | [] => .ok []
      | (field, value) :: rest => do return (field, ← bindOperand session value) :: (← bindPresets session rest)

    def userWritesAllowed (permission : WritePermission) (values : List (String × Value)) : Bool :=
      values.all fun v => permission.columns.contains v.1 && !(permission.presets.map (·.1)).contains v.1

    def writeColumnAllowed (schema : Schema) (permission : WritePermission) (assignment : Assignment) : Bool :=
      match findTable schema permission.target with
      | none => false
      | some table => findColumn table assignment.field == some assignment.column &&
        (permission.columns.contains assignment.field || (permission.presets.map (·.1)).contains assignment.field)

    def writePolicy (schema : Schema) (session : Session) (permission : WritePermission) : Except Error (Predicate × Predicate) := do
      let table ← match findTable schema permission.target with
        | none => .error (.unknownType permission.target)
        | some table => .ok table
      let condition ← resolveExpression schema table 0 (← bindExpression session 0 permission.conds)
      let check ← resolveExpression schema table 0 (← bindExpression session 0 permission.check)
      return (condition, check)

    def writePermitted (schema : Schema) (catalog : WriteCatalog) (session : Session) (plan : WritePlan) : Bool :=
      session.role == "admin" || match findWritePermission catalog session.role plan.target plan.kind with
        | none => false
        | some permission => match writePolicy schema session permission with
          | .error _ => false
          | .ok (condition, check) =>
            (plan.kind == .insert || hasConjunct condition plan.conds) &&
            (plan.kind == .delete || match plan.check with
              | .unchecked => false
              | .abort actual => predicateEq actual check) &&
            (writeColumns plan).all (writeColumnAllowed schema permission)

    def returningPermitted (schema : Schema) (session : Session) (target : String) (nodes : List Node) : Bool :=
      ((nodesScans nodes).flatMap scanTree).all (scanPermitted schema session) &&
        (nodesReads target nodes).all (fun c => columnPermitted schema session c.1 c.2)

    def resolveReturning (schema : Schema) (session : Session) (target : String) (children : List Selection) : Except Error (List Node) := do
      let visible := visibleSchema schema session.role
      let table ← match findTable visible target with
        | none => .error (.unknownType target)
        | some table => .ok table
      if !selectionValid (children.map (·.alias)) then .error (.invalidSelection target) else
      let nodes ← resolveNodes visible table 0 .row [] children
      let nodes ← if session.role == "admin" then .ok nodes else guardNodes schema session nodes
      if returningPermitted schema session target nodes then .ok nodes else .error (.invalidPermission target)

    def resolveWriteOutputs (schema : Schema) (session : Session) (target : String) : List Selection → Except Error (List WriteOutput)
      | [] => .ok []
      | selection :: rest => do
        if !plain selection then .error (.invalidSelection target) else
        let output ← if selection.name == "affected_rows" && selection.children.isEmpty then
            .ok (.count selection.alias)
          else if selection.name == "returning" then
            (resolveReturning schema session target selection.children).map (.rows selection.alias)
          else .error (.unknownField target selection.name)
        return output :: (← resolveWriteOutputs schema session target rest)

    def keyCondition (catalog : WriteCatalog) (target : String) (values : List (String × Value)) : Except Error (Expression String Value) := do
      let key ← match catalog.keys.find? (·.target == target) with
        | none => .error (.unknownRoot target)
        | some key => .ok key
      if key.columns.isEmpty || !distinct (values.map (·.1)) || values.length != key.columns.length ||
          !key.columns.all (fun c => values.any (fun v => v.1 == c && v.2 != .null)) then .error .invalidFilter
      else return .and (values.map fun v => .compare v.1 .eq v.2)

    def keyColumns (catalog : WriteCatalog) (table : Table) : List String :=
      match catalog.keys.find? (·.target == table.name) with
      | none => []
      | some key =>
        let columns := key.columns.filterMap (findColumn table)
        if columns.length == key.columns.length then columns else []

    def resolveWriteRows (table : Table) (presets : List (String × Value)) : List (List (String × Value)) → Except Error (List (List Assignment))
      | [] => .ok []
      | row :: rest => do
        if !distinct (row.map (·.1)) then .error .invalidFilter else
        return (← resolveAssignments table false (row ++ presets)) :: (← resolveWriteRows table presets rest)

    def conflictAsWrite (plan : WritePlan) (conflict : ConflictPlan) : WritePlan :=
      { plan with kind := .update, conflict := none, objects := [], assignments := conflict.assignments,
                  conds := conflict.conds, check := conflict.check }

    def resolveConflict (schema : Schema) (catalog : WriteCatalog) (session : Session) (table : Table)
        (input : ConflictInput) : Except Error ConflictPlan := do
      let key ← match catalog.keys.find? (·.target == table.name) with
        | none => .error (.unknownRoot table.name)
        | some key => .ok key
      if key.constraint != input.constraint || !distinct input.columns then .error .invalidFilter else
      let keys := key.columns.filterMap (findColumn table)
      let values := input.columns.map fun c => (c, Value.null)
      let permission := if session.role == "admin" then none else findWritePermission catalog session.role table.name .update
      if session.role != "admin" && permission.isNone then .error (.unknownRoot table.name) else
      let presets ← match permission with
        | none => .ok []
        | some p =>
          if !input.columns.isEmpty && p.presets.any (fun preset => key.columns.contains preset.1) then
            .error (.invalidPermission "conflict updates cannot preset primary-key columns")
          else if !userWritesAllowed p values then .error (.unknownField table.name "conflict column")
          else bindPresets session p.presets
      let assignments ← resolveAssignments table false values
      let defaults ← resolveAssignments table false presets
      let conds ← resolveFilter (visibleSchema schema session.role) table input.conds
      if !(predicateReads table.name conds).all (fun c => columnPermitted schema session c.1 c.2) then .error (.invalidPermission table.name) else
      let conds ← if session.role == "admin" then .ok conds else guardPredicate schema session conds
      let assignments := if assignments.isEmpty then [] else assignments.map (fun a => { a with excluded := true }) ++ defaults
      match permission with
      | none => return ⟨key.constraint, keys, assignments, conds, .unchecked⟩
      | some p => do
        let (condition, check) ← writePolicy schema session p
        return ⟨key.constraint, keys, assignments, applyWriteCondition .update conds condition, applyWriteCheck .update check⟩

    def resolveWriteRaw (schema : Schema) (catalog : WriteCatalog) (session : Session) (input : WriteInput) : Except Error WritePlan := do
      if !writeVisible catalog session.role input.target input.kind then .error (.unknownRoot input.target) else
      let table ← match findTable schema input.target with
        | none => .error (.unknownType input.target)
        | some table => .ok table
      if table.body != .relation then .error (.unknownRoot input.target) else
      let permission := if session.role == "admin" then none else findWritePermission catalog session.role input.target input.kind
      if (input.kind != .insert && (!input.objects.isEmpty || input.conflict.isSome)) ||
          (input.kind != .update && !(input.sets ++ input.increments).isEmpty) ||
          (input.kind == .insert && (input.byKey || input.conds.isSome || (input.single && input.objects.length != 1))) ||
          (input.byKey && !input.single) || (input.single && input.kind != .insert && !input.byKey) || (!input.byKey && !input.keys.isEmpty) then .error .invalidFilter else
      let supplied := input.objects.flatten ++ input.sets ++ input.increments
      let presets ← match permission with
        | none => .ok []
        | some p => if !userWritesAllowed p supplied then .error (.unknownField input.target "write column") else bindPresets session p.presets
      if !distinct ((input.sets ++ input.increments).map (·.1)) ||
          input.objects.length > maxFields || supplied.length > maxFields then .error .invalidFilter else
      let objects ← resolveWriteRows table presets input.objects
      let assignments ← resolveAssignments table false (input.sets ++ (if input.kind == .update then presets else []))
      let increments ← resolveAssignments table true input.increments
      let conds ← if input.byKey then (keyCondition catalog input.target input.keys).map some else .ok input.conds
      let conds ← resolveFilter (visibleSchema schema session.role) table conds
      if !(predicateReads input.target conds).all (fun c => columnPermitted schema session c.1 c.2) then .error (.invalidPermission input.target) else
      let conds ← if session.role == "admin" then .ok conds else guardPredicate schema session conds
      if !selectionValid (input.children.map (·.alias)) then .error (.invalidSelection input.target) else
      let outputs ← if input.single then (resolveReturning schema session input.target input.children).map fun ns => [.rows "" ns]
        else resolveWriteOutputs schema session input.target input.children
      let conflict ← match input.conflict with
        | none => .ok none
        | some conflict => (resolveConflict schema catalog session table conflict).map some
      let plan : WritePlan := ⟨table.name, table.schema, table.table, (table.columns.headD ⟨"", ""⟩).column, keyColumns catalog table, conflict, input.kind, input.single,
        objects, assignments ++ increments, conds, .unchecked, outputs⟩
      match permission with
      | none => .ok plan
      | some permission => do
        let (condition, check) ← writePolicy schema session permission
        return applyWritePermission plan condition check

    def userInputPermitted (catalog : WriteCatalog) (session : Session) (input : WriteInput) : Bool :=
      session.role == "admin" || match findWritePermission catalog session.role input.target input.kind with
        | none => false
        | some permission => userWritesAllowed permission (input.objects.flatten ++ input.sets ++ input.increments)

    def writeOutputsPermitted (schema : Schema) (session : Session) (plan : WritePlan) : Bool :=
      plan.outputs.all fun output => match output with
        | .count _ => true
        | .rows _ children => returningPermitted schema session plan.target children

    def conflictPermitted (schema : Schema) (catalog : WriteCatalog) (session : Session) (plan : WritePlan) : Bool :=
      plan.conflict.all fun conflict => writePermitted schema catalog session (conflictAsWrite plan conflict)

    def writeDeclared (schema : Schema) (plan : WritePlan) : Bool :=
      schema.tables.any fun table => table.name == plan.target && table.schema == plan.schema && table.table == plan.table

    def resolveWrite (schema : Schema) (catalog : WriteCatalog) (session : Session) (input : WriteInput) : Except Error WritePlan := do
      let plan ← resolveWriteRaw schema catalog session input
      if writePermitted schema catalog session plan && userInputPermitted catalog session input &&
          writeOutputsPermitted schema session plan && conflictPermitted schema catalog session plan &&
          writeDeclared schema plan then .ok plan else .error (.invalidPermission input.target)

    theorem resolveWrite_validated (schema : Schema) (catalog : WriteCatalog) (session : Session)
        (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan) :
        writePermitted schema catalog session plan = true ∧ userInputPermitted catalog session input = true ∧
          writeOutputsPermitted schema session plan = true := by
      simp only [resolveWrite, bind, Except.bind] at h
      repeat' first | split at h | cases h
      all_goals simp_all [Bool.and_eq_true]

    theorem resolveWrite_conflict (schema : Schema) (catalog : WriteCatalog) (session : Session)
        (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan) :
        conflictPermitted schema catalog session plan = true := by
      simp only [resolveWrite, bind, Except.bind] at h
      repeat' first | split at h | cases h
      all_goals simp_all [Bool.and_eq_true]

    theorem resolveWrite_declared (schema : Schema) (catalog : WriteCatalog) (session : Session)
        (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan) :
        ∃ table ∈ schema.tables, table.name = plan.target ∧ table.schema = plan.schema ∧ table.table = plan.table := by
      have declared : writeDeclared schema plan = true := by
        simp only [resolveWrite, bind, Except.bind] at h
        repeat' first | split at h | cases h
        all_goals simp_all [Bool.and_eq_true]
      simpa [writeDeclared, List.any_eq_true, Bool.and_eq_true, and_assoc] using declared

    theorem resolveWrite_permissions (schema : Schema) (catalog : WriteCatalog) (session : Session)
        (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
        (role : session.role ≠ "admin") :
        ∃ permission, findWritePermission catalog session.role plan.target plan.kind = some permission ∧
          ∃ condition check, writePolicy schema session permission = .ok (condition, check) ∧
            (plan.kind = .insert ∨ plan.conds = condition ∨ ∃ es, plan.conds = .and es ∧ condition ∈ es) ∧
            (plan.kind = .delete ∨ plan.check = .abort check) ∧
            (∀ assignment ∈ writeColumns plan, writeColumnAllowed schema permission assignment = true) := by
      have permitted := (resolveWrite_validated schema catalog session input plan h).1
      simp only [writePermitted, Bool.or_eq_true, beq_iff_eq] at permitted
      rcases permitted with denied | permitted
      · exact False.elim (role denied)
      · split at permitted
        · cases permitted
        · rename_i permission found
          refine ⟨permission, found, ?_⟩
          split at permitted
          · cases permitted
          · rename_i condition check policy
            simp only [Bool.and_eq_true, Bool.or_eq_true, beq_iff_eq] at permitted
            refine ⟨condition, check, policy, ?_, ?_, List.all_eq_true.mp permitted.2⟩
            · rcases permitted.1.1 with hi | hc
              · exact Or.inl hi
              · exact Or.inr ((hasConjunct_iff _ _).mp hc)
            · rcases permitted.1.2 with hd | hc
              · exact Or.inl hd
              · cases he : plan.check <;> simp_all [predicateEq_iff]

    theorem resolveWrite_tables (schema : Schema) (catalog : WriteCatalog) (session : Session)
        (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
        (role : session.role ≠ "admin") :
        ∃ permission ∈ catalog.permissions, permission.role = session.role ∧
          permission.target = plan.target ∧ permission.kind = plan.kind := by
      obtain ⟨permission, found, _⟩ := resolveWrite_permissions schema catalog session input plan h role
      have member := List.mem_of_find?_eq_some found
      have names := List.find?_some found
      exact ⟨permission, member, by simpa [Bool.and_eq_true, and_assoc] using names⟩

    theorem resolveWrite_user_columns (schema : Schema) (catalog : WriteCatalog) (session : Session)
        (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
        (role : session.role ≠ "admin") :
        ∃ permission, findWritePermission catalog session.role input.target input.kind = some permission ∧
          ∀ value ∈ input.objects.flatten ++ input.sets ++ input.increments,
            value.1 ∈ permission.columns ∧ value.1 ∉ permission.presets.map (·.1) := by
      have allowed := (resolveWrite_validated schema catalog session input plan h).2.1
      simp only [userInputPermitted, Bool.or_eq_true, beq_iff_eq] at allowed
      rcases allowed with denied | allowed
      · exact False.elim (role denied)
      · split at allowed
        · cases allowed
        · refine ⟨_, by assumption, ?_⟩
          intro value member
          have hv := List.all_eq_true.mp allowed value member
          simpa using hv

    theorem resolveWrite_returning_conditions (schema : Schema) (catalog : WriteCatalog) (session : Session)
        (input : WriteInput) (plan : WritePlan) (h : resolveWrite schema catalog session input = .ok plan)
        (role : session.role ≠ "admin") (alias : String) (nodes : List Node)
        (output : WriteOutput.rows alias nodes ∈ plan.outputs) :
        ∀ scan ∈ (nodesScans nodes).flatMap scanTree, ∃ condition,
          roleCondition schema session scan.name = .ok condition ∧
          (scan.conds = condition ∨ ∃ es, scan.conds = .and es ∧ condition ∈ es) := by
      have allowed := (resolveWrite_validated schema catalog session input plan h).2.2
      have hn := List.all_eq_true.mp allowed (.rows alias nodes) output
      simp only [returningPermitted, Bool.and_eq_true] at hn
      intro scan member
      exact scanPermitted_condition schema session scan (List.all_eq_true.mp hn.1 scan member) role

    theorem resolveReturning_permissions (schema : Schema) (session : Session) (target : String)
        (children : List Selection) (nodes : List Node) (h : resolveReturning schema session target children = .ok nodes) :
        returningPermitted schema session target nodes = true := by
      simp only [resolveReturning, bind, Except.bind] at h
      repeat' first | split at h | cases h
      all_goals assumption

    mutual
    def snapshotPredicate (target : String) : Predicate → Predicate
      | .compare f op v => .compare f op v
      | .member f neg vs => .member f neg vs
      | .isNull f b => .isNull f b
      | .and es => .and (snapshotPredicates target es)
      | .or es => .or (snapshotPredicates target es)
      | .not e => .not (snapshotPredicate target e)
      | .exists scan ps cs => .exists (snapshotScan target scan) ps cs
    def snapshotPredicates (target : String) : List Predicate → List Predicate
      | [] => []
      | e :: es => snapshotPredicate target e :: snapshotPredicates target es
    def snapshotScan (target : String) : Scan → Scan
      | .mk name source conds order limit offset =>
        .mk name (if name == target then .table "" "w0" else source)
          (snapshotPredicate target conds) order limit offset
    end

    mutual
    def snapshotNode (target : String) : Node → Node
      | .column alias leaf => .column alias leaf
      | .group alias children => .group alias (snapshotNodes target children)
      | .nodes alias order limit children => .nodes alias order limit (snapshotNodes target children)
      | .relation alias kind scan ps cs children =>
        .relation alias kind (snapshotScan target scan) ps cs (snapshotNodes target children)
    def snapshotNodes (target : String) : List Node → List Node
      | [] => []
      | node :: nodes => snapshotNode target node :: snapshotNodes target nodes
    end

    def tokenCommas : List (List Tok) → List Tok
      | [] => []
      | [x] => x
      | x :: y :: rest => x ++ lift [.raw ","] ++ tokenCommas (y :: rest)

    def writeCheckToks (check : WriteCheck) : List Tok :=
      match check with
      | .unchecked => []
      | .abort condition => lift [.raw ", CAST(CASE WHEN"] ++ expressionToks 0 "s" condition ++
        lift [.raw "THEN '1' ELSE 'rusuna: permission check failed' || left(", .col "s" "ctid", .raw "::text, 0) END AS integer) AS", .ident "check__constraint"]

    def assignmentToks (assignment : Assignment) : List Tok :=
      lift [.ident assignment.column, .raw "="] ++
        (if assignment.increment then lift [.col "s" assignment.column, .raw "+"] else []) ++ (if assignment.excluded then lift [.col "excluded" assignment.column] else [.param assignment.value])

    def conflictToks (conflict : ConflictPlan) : List Tok :=
      lift [.raw "ON CONFLICT ON CONSTRAINT", .ident conflict.constraint] ++
        (if conflict.assignments.isEmpty then lift [.raw "DO NOTHING"] else
          lift [.raw "DO UPDATE SET"] ++ tokenCommas (conflict.assignments.map assignmentToks) ++
            lift [.raw "WHERE"] ++ expressionToks 0 "s" conflict.conds)

    def conflictCheckToks (insertCheck updateCheck : WriteCheck) : List Tok :=
      let check := fun c => match c with
        | WriteCheck.unchecked => lift [.raw "true"]
        | .abort condition => expressionToks 0 "s" condition
      lift [.raw ", CAST(CASE WHEN (CASE WHEN", .col "s" "xmax", .raw "= 0 THEN"] ++ check insertCheck ++
        lift [.raw "ELSE"] ++ check updateCheck ++ lift [.raw "END) THEN '1' ELSE 'rusuna: permission check failed' || left(", .col "s" "ctid", .raw "::text, 0) END AS integer) AS", .ident "check__constraint"]

    def revisitsTarget (plan : WritePlan) : Bool :=
      plan.outputs.any fun output => match output with
        | .count _ => false
        | .rows _ children => ((nodesScans children).flatMap scanTree).any (·.name == plan.target)

    def snapshotJoinLex (schema table : String) (keys : List String) : List Lex :=
      [sourceLex schema table, .raw "AS", .ident "b0", .raw "WHERE"] ++ (match keys with
        | [] => [.col "s" "ctid", .raw "=", .col "b0" "ctid"]
        | key :: rest => [.col "s" key, .raw "=", .col "b0" key] ++ rest.flatMap fun c => [.raw "AND", .col "s" c, .raw "=", .col "b0" c]) ++
        [.raw "AND ("]

    def valueToks (row : List Assignment) (column : String) : List Tok :=
      match row.find? (fun entry => entry.column == column) with
      | none => lift [.raw "DEFAULT"]
      | some assignment => [.param assignment.value]

    def insertToks (defaultColumn : String) (rows : List (List Assignment)) : List Tok :=
      let written := (rows.flatten.map (fun entry => entry.column)).eraseDups
      let columns := if !written.isEmpty then written else if defaultColumn == "" then [] else [defaultColumn]
      if columns.isEmpty then
        if rows.length == 1 then lift [.raw "DEFAULT VALUES"] else
        lift [.raw "SELECT FROM generate_series(1,", .nat rows.length, .raw ")"]
      else
        lift ([.raw "("] ++ commas (columns.map fun c => [.ident c]) ++ [.raw ") VALUES"]) ++
          tokenCommas (rows.map fun row => lift [.raw "("] ++ tokenCommas (columns.map (valueToks row)) ++ lift [.raw ")"])

    def writeBodyToks (plan : WritePlan) : List Tok :=
      let overlay := revisitsTarget plan
      let joined := overlay && (plan.kind == .update || !plan.keys.isEmpty)
      let join := lift (snapshotJoinLex plan.schema plan.table plan.keys)
      let table := lift [sourceLex plan.schema plan.table, .raw "AS", .ident "s"]
      let returning := lift [.raw "RETURNING", .ident "s", .raw "AS", .ident "t0", .raw ","] ++
        lift [if plan.kind == .insert then .raw "NULL::tid" else if joined then .col "b0" "ctid" else if plan.kind == .update then .raw "NULL::tid" else .col "s" "ctid",
          .raw "AS", .ident "k0"] ++ (match plan.conflict with
        | some conflict => if conflict.assignments.isEmpty then writeCheckToks plan.check else conflictCheckToks plan.check conflict.check
        | none => writeCheckToks plan.check)
      match plan.kind with
      | .insert =>
        if plan.objects.isEmpty then lift [.raw "SELECT", .ident "s", .raw "AS", .ident "t0", .raw ",", .col "s" "ctid", .raw "AS", .ident "k0", .raw "FROM"] ++ table ++ lift [.raw "WHERE false"] else
        lift [.raw "INSERT INTO"] ++ table ++ insertToks plan.defaultColumn plan.objects ++ (plan.conflict.toList.flatMap conflictToks) ++ returning
      | .update =>
        if plan.assignments.isEmpty then lift [.raw "SELECT", .ident "s", .raw "AS", .ident "t0", .raw ",", .col "s" "ctid", .raw "AS", .ident "k0", .raw "FROM"] ++ table ++ lift [.raw "WHERE false"] else
        lift [.raw "UPDATE"] ++ table ++ lift [.raw "SET"] ++ tokenCommas (plan.assignments.map assignmentToks) ++
          (if joined then lift [.raw "FROM"] ++ join ++ expressionToks 0 "s" plan.conds ++ lift [.raw ")"]
            else lift [.raw "WHERE"] ++ expressionToks 0 "s" plan.conds) ++ returning
      | .delete => lift [.raw "DELETE FROM"] ++ table ++
        (if joined then lift [.raw "USING"] ++ join ++ expressionToks 0 "s" plan.conds ++ lift [.raw ")"]
          else lift [.raw "WHERE"] ++ expressionToks 0 "s" plan.conds) ++ returning

    def returningToks (single : Bool) (children : List Node) : List Tok :=
      lift ([.raw "(SELECT"] ++ (if single then rowLex 0 true children else
        [.raw "coalesce(json_agg("] ++ rowLex 0 true children ++ [.raw "), '[]')"]) ++
        [.raw "FROM", .ident (rName 0), .raw "AS", .ident (tName 0)]) ++ joinsToks 0 0 true children ++ lift [.raw ")"]

    def writeOutputToks (single : Bool) : WriteOutput → List Tok
      | .count alias => lift [.string alias, .raw ", (SELECT count(*) FROM", .ident (rName 0), .raw ")"]
      | .rows alias children => (if single then [] else lift [.string alias, .raw ","]) ++ returningToks single children

    def emitWrite (plan : WritePlan) : List Tok :=
      let outputs := plan.outputs.map fun output => match output with
        | .count alias => WriteOutput.count alias
        | .rows alias children => .rows alias (snapshotNodes plan.target children)
      let excluded := match plan.conflict with
        | none => [.raw "SELECT 1 FROM", .ident "m0", .raw "WHERE", .col "m0" "k0", .raw "=", .col "s" "ctid"]
        | some conflict => [.raw "SELECT 1 FROM", .ident (rName 0), .raw "AS", .ident "b0", .raw "WHERE true"] ++
            conflict.keys.flatMap (fun c => [.raw "AND", .col "s" c, .raw "=", .col "b0" c])
      lift [.raw "WITH", .ident "m0", .raw "AS ("] ++ writeBodyToks plan ++
        lift [.raw "),", .ident (rName 0), .raw "AS (SELECT (", .ident "t0", .raw ").* FROM", .ident "m0"] ++
        (if revisitsTarget plan then
          lift ([.raw "),", .ident "w0", .raw "AS (SELECT", .ident "s", .raw ".* FROM", sourceLex plan.schema plan.table,
            .raw "AS", .ident "s", .raw "WHERE NOT EXISTS ("] ++ excluded ++ [.raw ")"]) ++
          (if plan.kind == .delete then [] else lift [.raw "UNION ALL SELECT * FROM", .ident (rName 0)])
        else []) ++
        lift [.raw ") SELECT"] ++
        (if plan.single then outputs.flatMap (writeOutputToks true) else
          lift [.raw "json_build_object("] ++ tokenCommas (outputs.map (writeOutputToks false)) ++ lift [.raw ")"])

    def runWrite (schema : Schema) (catalog : WriteCatalog) (session : Session) (input : WriteInput) : Except Error Compiled :=
      (resolveWrite schema catalog session input).map fun plan => render (emitWrite plan)

    theorem emitWrite_slots (plan : WritePlan) :
        slots (emitWrite plan) = List.range' 1 (render (emitWrite plan)).params.length :=
      slots_numbered (emitWrite plan)

    theorem resolveWrite_secure (schema : Schema) (catalog : WriteCatalog) (session : Session) (input : WriteInput) :
        match resolveWrite schema catalog session input with
        | .error _ => True
        | .ok plan => writePermitted schema catalog session plan = true ∧
          userInputPermitted catalog session input = true ∧ writeOutputsPermitted schema session plan = true ∧
          conflictPermitted schema catalog session plan = true := by
      cases h : resolveWrite schema catalog session input with
      | error _ => trivial
      | ok plan =>
        have valid := resolveWrite_validated schema catalog session input plan h
        exact ⟨valid.1, valid.2.1, valid.2.2, resolveWrite_conflict schema catalog session input plan h⟩

    theorem runWrite_accepts (schema : Schema) (catalog : WriteCatalog) (session : Session) (input : WriteInput) :
        (runWrite schema catalog session input).isOk = (resolveWrite schema catalog session input).isOk := by
      exact success_map _ _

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

    theorem tokenCommas_values (groups : List (List Tok)) :
        (tokenCommas groups).filterMap tokValue = groups.flatMap (fun entry => entry.filterMap tokValue) := by
      induction groups with
      | nil => rfl
      | cons x rest ih =>
        cases rest with
        | nil => simp [tokenCommas]
        | cons y rest => simp_all [tokenCommas, lift_values]

    theorem writeCheckToks_values (check : WriteCheck) :
        (writeCheckToks check).filterMap tokValue = writeCheckValues check := by
      cases check <;> simp [writeCheckToks, writeCheckValues, lift_values, expressionToks_values]

    theorem conflictCheckToks_values (insertCheck updateCheck : WriteCheck) :
        (conflictCheckToks insertCheck updateCheck).filterMap tokValue =
          writeCheckValues insertCheck ++ writeCheckValues updateCheck := by
      cases insertCheck <;> cases updateCheck <;>
        simp [conflictCheckToks, writeCheckValues, lift_values, expressionToks_values]

    theorem assignmentToks_values (assignment : Assignment) :
        (assignmentToks assignment).filterMap tokValue = assignmentValues assignment := by
      cases he : assignment.excluded <;> cases hi : assignment.increment <;>
        simp [assignmentToks, assignmentValues, he, hi, lift_values, tokValue]

    theorem conflictToks_values (conflict : ConflictPlan) :
        (conflictToks conflict).filterMap tokValue = conflictValues conflict := by
      cases h : conflict.assignments.isEmpty <;>
        simp [conflictToks, conflictValues, h, lift_values, tokenCommas_values, expressionToks_values,
          List.flatMap_map, assignmentToks_values]

    theorem rowToks_values (columns : List String) (row : List Assignment) :
        (tokenCommas (columns.map (valueToks row))).filterMap tokValue = rowValues columns row := by
      rw [tokenCommas_values, List.flatMap_map, rowValues]
      congr 1
      funext c
      cases h : row.find? (fun entry => entry.column == c) <;> simp [valueToks, h, lift_values, tokValue]

    theorem rowValues_unwritten (columns : List String) (rows : List (List Assignment))
        (h : (rows.flatten.map (fun entry => entry.column)).eraseDups.isEmpty = true) :
        rows.flatMap (rowValues columns) = [] := by
      have empty : rows.flatten = [] := by
        cases hf : rows.flatten with
        | nil => rfl
        | cons a rest => simp [hf, List.eraseDups_cons] at h
      rw [List.flatten_eq_nil_iff] at empty
      rw [List.flatMap_eq_nil_iff]
      intro row member
      simp [empty row member, rowValues]

    theorem insertToks_values (defaultColumn : String) (rows : List (List Assignment)) :
        (insertToks defaultColumn rows).filterMap tokValue =
          rows.flatMap (rowValues (rows.flatten.map (fun entry => entry.column)).eraseDups) := by
      unfold insertToks
      dsimp only
      cases written : (rows.flatten.map (fun entry => entry.column)).eraseDups with
      | nil =>
        have unwritten (columns : List String) := rowValues_unwritten columns rows (by rw [written]; rfl)
        rw [unwritten]
        by_cases fallback : (defaultColumn == "") = true
        . simp only [fallback, List.isEmpty_nil, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
          split <;> simp only [lift_values]
        . simp only [fallback, List.isEmpty_nil, List.isEmpty_cons, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
            List.filterMap_append, lift_values, List.nil_append]
          rw [tokenCommas_values, List.flatMap_map, ← unwritten [defaultColumn]]
          congr 1
          funext row
          simp only [List.filterMap_append, lift_values, List.nil_append, List.append_nil, rowToks_values]
      | cons c cs =>
        simp only [List.isEmpty_cons, Bool.not_false, Bool.false_eq_true, ↓reduceIte, List.filterMap_append,
          lift_values, List.nil_append]
        rw [tokenCommas_values, List.flatMap_map]
        congr 1
        funext row
        simp only [List.filterMap_append, lift_values, List.nil_append, List.append_nil, rowToks_values]

    theorem writeBodyToks_values (plan : WritePlan) :
        (writeBodyToks plan).filterMap tokValue = writeBodyValues plan := by
      obtain ⟨target, schema, table, defaultColumn, keys, conflict, kind, single, objects, assignments, conds, check, outputs⟩ := plan
      cases kind with
      | insert =>
        by_cases empty : objects.isEmpty = true
        . simp only [writeBodyToks, writeBodyValues, empty, ↓reduceIte, List.filterMap_append, lift_values, List.append_nil]
        . simp only [writeBodyToks, writeBodyValues, empty, Bool.false_eq_true, ↓reduceIte, List.filterMap_append, lift_values,
            List.append_nil, List.nil_append, insertToks_values, checkValues]
          cases conflict with
          | none => simp [writeCheckToks_values]
          | some conflict => cases none : conflict.assignments.isEmpty <;>
              simp_all [writeCheckToks_values, conflictCheckToks_values, conflictToks_values]
      | update =>
        by_cases empty : assignments.isEmpty = true
        . simp only [writeBodyToks, writeBodyValues, empty, ↓reduceIte, List.filterMap_append, lift_values, List.append_nil]
        . simp only [writeBodyToks, writeBodyValues, empty, Bool.false_eq_true, ↓reduceIte, List.filterMap_append, lift_values,
            List.append_nil, List.nil_append, tokenCommas_values, List.flatMap_map, assignmentToks_values, checkValues]
          cases conflict with
          | none => split <;> simp [writeCheckToks_values, lift_values, expressionToks_values]
          | some conflict => cases none : conflict.assignments.isEmpty <;> split <;>
              simp_all [writeCheckToks_values, conflictCheckToks_values, lift_values, expressionToks_values]
      | delete =>
        simp only [writeBodyToks, writeBodyValues, List.filterMap_append, lift_values, List.append_nil, List.nil_append, checkValues]
        cases conflict with
        | none => split <;> simp [writeCheckToks_values, lift_values, expressionToks_values]
        | some conflict => cases none : conflict.assignments.isEmpty <;> split <;>
            simp_all [writeCheckToks_values, conflictCheckToks_values, lift_values, expressionToks_values]

    theorem returningToks_values (single : Bool) (children : List Node) :
        (returningToks single children).filterMap tokValue = nodesValues children := by
      simp [returningToks, lift_values, joinsToks_values]

    theorem emitWrite_values (plan : WritePlan) : (emitWrite plan).filterMap tokValue = writeValues plan := by
      have outputs (single : Bool) : (plan.outputs.map fun output => match output with
          | .count alias => WriteOutput.count alias
          | .rows alias children => .rows alias (snapshotNodes plan.target children)).flatMap
            (fun output => (writeOutputToks single output).filterMap tokValue) =
          plan.outputs.flatMap (writeOutputValues plan.target) := by
        rw [List.flatMap_map]
        congr 1
        funext output
        cases output <;> cases single <;>
          simp [writeOutputToks, writeOutputValues, lift_values, returningToks_values]
      have unioned : (if plan.kind == .delete then [] else lift [.raw "UNION ALL SELECT * FROM", .ident (rName 0)]).filterMap tokValue = [] := by
        split <;> rfl
      unfold emitWrite writeValues
      dsimp only
      by_cases overlay : revisitsTarget plan = true <;> by_cases single : plan.single = true <;>
        simp only [overlay, single, Bool.false_eq_true, ↓reduceIte, List.filterMap_append, lift_values, unioned, writeBodyToks_values,
          List.nil_append, List.append_nil, tokenCommas_values, List.filterMap_flatMap]
      . exact congrArg _ (outputs true)
      . rw [List.flatMap_map]
        exact congrArg _ (outputs false)
      . exact congrArg _ (outputs true)
      . rw [List.flatMap_map]
        exact congrArg _ (outputs false)

    theorem emitWrite_params (plan : WritePlan) : (render (emitWrite plan)).params = writeValues plan := by
      simp [render, emitWrite_values]

    theorem runWrite_params (schema : Schema) (catalog : WriteCatalog) (session : Session) (input : WriteInput) :
        (runWrite schema catalog session input).toOption.map (fun entry => entry.params) =
          (resolveWrite schema catalog session input).toOption.map writeValues := by
      cases h : resolveWrite schema catalog session input <;>
        simp [runWrite, h, Except.map, Except.toOption, emitWrite_params]

    def runPrimaryKey (schema : Schema) (catalog : WriteCatalog) (session : Session) (target : String)
        (values : List (String × Value)) (children : List Selection) : Except Error Compiled := do
      let conds ← keyCondition catalog target values
      let root : RootField := ⟨"by_pk", target, .single, none⟩
      let query ← resolve { schema with roots := [root] } session ⟨"by_pk", "by_pk", [], some conds, [], none, none, children⟩
      return render (lift [.raw "WITH", .ident (rName 0), .raw "AS ("] ++ scanToks query.scan [.raw "true"] ++
        lift [.raw ") SELECT"] ++ returningToks true query.children)
    "#
}
