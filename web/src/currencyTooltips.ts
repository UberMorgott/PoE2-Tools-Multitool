import { formatCost, formatLabel } from './api';
import { formatTierStatText } from './modSearch';
import { CATALYST_OPTIONS } from './types';
import type { CatalogCurrencyDto, ModLangMode, WandModFamilyDto, WandModTierDto } from './types';

const CATALYST_KIND_TO_SLUG = new Map<string, string>(
  CATALYST_OPTIONS.map((opt) => [opt.id, opt.slug]),
);

export interface CurrencyTooltipInfo {
  title: string;
  body: string;
  price?: string;
}

export interface CurrencyTooltipOpts {
  currencies?: CatalogCurrencyDto[] | null;
  families?: WandModFamilyDto[] | null;
  lang?: ModLangMode;
  divRate?: number;
  itemClassId?: string;
  currencySlugs?: Record<string, string> | null;
}

interface CurrencyMeta {
  en: string;
  ru: string;
  descRu: string;
  descEn: string;
}

const CURRENCY_META: Record<string, CurrencyMeta> = {
  // Base / Greater / Perfect Orbs
  'orb-of-transmutation': {
    en: 'Orb of Transmutation',
    ru: 'Сфера превращения',
    descRu: 'Улучшает обычный (белый) предмет до волшебного (синего) с 1 случайным модом.',
    descEn: 'Upgrades a Normal item to Magic with 1 random modifier.',
  },
  'greater-orb-of-transmutation': {
    en: 'Greater Orb of Transmutation',
    ru: 'Великая сфера превращения',
    descRu: 'Улучшает обычный предмет до волшебного с 1 модом (минимальный тир ≥ ilvl 44).',
    descEn: 'Upgrades a Normal item to Magic with 1 modifier (minimum mod level 44).',
  },
  'perfect-orb-of-transmutation': {
    en: 'Perfect Orb of Transmutation',
    ru: 'Совершенная сфера превращения',
    descRu: 'Улучшает обычный предмет до волшебного с 1 модом (минимальный тир ≥ ilvl 70).',
    descEn: 'Upgrades a Normal item to Magic with 1 modifier (minimum mod level 70).',
  },
  'orb-of-augmentation': {
    en: 'Orb of Augmentation',
    ru: 'Сфера усиления',
    descRu: 'Добавляет 1 случайный мод на волшебный предмет (до 2 модов).',
    descEn: 'Augments a Magic item with a new random modifier (up to 2 total).',
  },
  'greater-orb-of-augmentation': {
    en: 'Greater Orb of Augmentation',
    ru: 'Великая сфера усиления',
    descRu: 'Добавляет 1 случайный мод на волшебный предмет (минимальный тир ≥ ilvl 44).',
    descEn: 'Augments a Magic item with a new modifier (minimum mod level 44).',
  },
  'perfect-orb-of-augmentation': {
    en: 'Perfect Orb of Augmentation',
    ru: 'Совершенная сфера усиления',
    descRu: 'Добавляет 1 случайный мод на волшебный предмет (минимальный тир ≥ ilvl 70).',
    descEn: 'Augments a Magic item with a new modifier (minimum mod level 70).',
  },
  'regal-orb': {
    en: 'Regal Orb',
    ru: 'Сфера царей',
    descRu: 'Улучшает волшебный предмет до редкого, добавляя 1 случайный мод.',
    descEn: 'Upgrades a Magic item to Rare, adding 1 random modifier.',
  },
  'greater-regal-orb': {
    en: 'Greater Regal Orb',
    ru: 'Великая сфера царей',
    descRu: 'Улучшает волшебный предмет до редкого, добавляя 1 мод (минимальный тир ≥ ilvl 35).',
    descEn: 'Upgrades a Magic item to Rare, adding 1 modifier (minimum mod level 35).',
  },
  'perfect-regal-orb': {
    en: 'Perfect Regal Orb',
    ru: 'Совершенная сфера царей',
    descRu: 'Улучшает волшебный предмет до редкого, добавляя 1 мод (минимальный тир ≥ ilvl 50).',
    descEn: 'Upgrades a Magic item to Rare, adding 1 modifier (minimum mod level 50).',
  },
  'exalted-orb': {
    en: 'Exalted Orb',
    ru: 'Сфера возвышения',
    descRu: 'Добавляет 1 случайный мод на редкий предмет (до 6 модов).',
    descEn: 'Adds 1 random modifier to a Rare item (up to 6 modifiers).',
  },
  'greater-exalted-orb': {
    en: 'Greater Exalted Orb',
    ru: 'Великая сфера возвышения',
    descRu: 'Добавляет 1 случайный мод на редкий предмет (минимальный тир ≥ ilvl 35).',
    descEn: 'Adds 1 random modifier to a Rare item (minimum mod level 35).',
  },
  'perfect-exalted-orb': {
    en: 'Perfect Exalted Orb',
    ru: 'Совершенная сфера возвышения',
    descRu: 'Добавляет 1 случайный мод на редкий предмет (минимальный тир ≥ ilvl 50).',
    descEn: 'Adds 1 random modifier to a Rare item (minimum mod level 50).',
  },
  'chaos-orb': {
    en: 'Chaos Orb',
    ru: 'Сфера хаоса',
    descRu: 'Удаляет 1 случайный нерасколотый мод с редкого предмета и добавляет 1 новый случайный мод.',
    descEn: 'Removes 1 random non-fractured modifier from a Rare item and adds 1 new random modifier.',
  },
  'greater-chaos-orb': {
    en: 'Greater Chaos Orb',
    ru: 'Великая сфера хаоса',
    descRu: 'Удаляет 1 случайный нерасколотый мод и добавляет 1 новый мод (минимальный тир ≥ ilvl 35).',
    descEn: 'Removes 1 random non-fractured modifier and adds 1 new modifier (minimum mod level 35).',
  },
  'perfect-chaos-orb': {
    en: 'Perfect Chaos Orb',
    ru: 'Совершенная сфера хаоса',
    descRu: 'Удаляет 1 случайный нерасколотый мод и добавляет 1 новый мод (минимальный тир ≥ ilvl 50).',
    descEn: 'Removes 1 random non-fractured modifier and adds 1 new modifier (minimum mod level 50).',
  },
  'orb-of-annulment': {
    en: 'Orb of Annulment',
    ru: 'Сфера отмены',
    descRu: 'Удаляет 1 случайный нерасколотый мод с волшебного или редкого предмета.',
    descEn: 'Removes 1 random non-fractured modifier from a Magic or Rare item.',
  },
  'divine-orb': {
    en: 'Divine Orb',
    ru: 'Божественная сфера',
    descRu: 'Перебрасывает числовые значения всех обычных модов в пределах их текущих тиров.',
    descEn: 'Randomises the numeric values of explicit modifiers within their current tiers.',
  },
  'blessed-orb': {
    en: 'Blessed Orb',
    ru: 'Благодатная сфера',
    descRu: 'Перебрасывает числовые значения собственных (implicit) модов предмета. Также сбрасывает предсказание Пряди Хинекоры.',
    descEn: "Randomises the numeric values of implicit modifiers. Also resets Hinekora's Lock foresight.",
  },
  'vaal-orb': {
    en: 'Vaal Orb',
    ru: 'Сфера ваал',
    descRu: 'Непредсказуемо оскверняет предмет (имплисит, гнёзда, переброс модов или без изменений). Осквернённый предмет нельзя крафтить дальше.',
    descEn: 'Unpredictably corrupts an item (implicit, sockets, reroll, or no change). Corrupted items cannot be modified further.',
  },
  'orb-of-alchemy': {
    en: 'Orb of Alchemy',
    ru: 'Сфера алхимии',
    descRu: 'Улучшает обычный или волшебный предмет до редкого с 4 случайными модами.',
    descEn: 'Upgrades a Normal or Magic item to Rare with 4 random modifiers.',
  },
  'orb-of-chance': {
    en: 'Orb of Chance',
    ru: 'Сфера удачи',
    descRu: 'Случайно превращает обычный предмет в уникальный на этой базе или уничтожает его.',
    descEn: 'Unpredictably upgrades a Normal item to Unique on the same base or destroys it.',
  },
  'fracturing-orb': {
    en: 'Fracturing Orb',
    ru: 'Раскалывающая сфера',
    descRu: 'Навсегда фиксирует (раскалывает) 1 случайный мод на редком предмете (в 1.0 требуется ≥ 4 раскалываемых модов).',
    descEn: 'Permanently fractures (locks) 1 random modifier on a Rare item (in 1.0 requires ≥ 4 fracturable modifiers).',
  },
  'artificers-orb': {
    en: "Artificer's Orb",
    ru: 'Сфера ремесленника',
    descRu: 'Добавляет 1 гнездо для рун/ядер душ в оружие или броню (до лимита класса).',
    descEn: 'Adds 1 augment socket to a weapon or armour piece (up to class limit).',
  },
  'hinekoras-lock': {
    en: "Hinekora's Lock",
    ru: 'Прядь Хинекоры',
    descRu: 'Показывает точный исход следующего применения валюты. Любое другое изменение предмета сбрасывает предсказание.',
    descEn: 'Foresees the exact outcome of the next currency item applied. Any other modification resets the foresight.',
  },
  // Runes
  'astrids-creativity': {
    en: "Astrid's Creativity",
    ru: 'Изобретательность Астрид',
    descRu: 'Руна (+1 к лимиту крафтовых/сплавных модов на предмете с гнездом). Позволяет совместить 2 сплавных/сущностных мода.',
    descEn: 'Socketable rune (+1 crafted/alloy modifier limit on the item). Allows stacking 2 Alloy/Essence-only modifiers.',
  },
  // Omens
  'omen-of-sinistral-exaltation': {
    en: 'Omen of Sinistral Exaltation',
    ru: 'Предзнаменование левого возвышения',
    descRu: 'Следующая Сфера возвышения гарантированно добавит ПРЕФИКС.',
    descEn: 'Next Exalted Orb is guaranteed to add a PREFIX.',
  },
  'omen-of-dextral-exaltation': {
    en: 'Omen of Dextral Exaltation',
    ru: 'Предзнаменование правого возвышения',
    descRu: 'Следующая Сфера возвышения гарантированно добавит СУФФИКС.',
    descEn: 'Next Exalted Orb is guaranteed to add a SUFFIX.',
  },
  'omen-of-greater-exaltation': {
    en: 'Omen of Greater Exaltation',
    ru: 'Предзнаменование великого возвышения',
    descRu: 'Следующая Сфера возвышения добавит 2 случайных мода вместо 1.',
    descEn: 'Next Exalted Orb adds 2 random modifiers instead of 1.',
  },
  'omen-of-catalysing-exaltation': {
    en: 'Omen of Catalysing Exaltation',
    ru: 'Предзнаменование катализованного возвышения',
    descRu: 'Поглощает качество Катализатора на кольце/амулете, повышая шанс выпадения модов совпадающего тега при следующей Сфере возвышения (~×5 при 20%, ~×7.4 при 40% на Кольце Разлома, ~×8.0 при 45% на Очищенном кольце Разлома).',
    descEn: 'Consumes Catalyst quality on a Ring/Amulet to boost the chance of rolling matching-tag modifiers on the next Exalted Orb (~×5 at 20%, ~×7.4 at 40% on Breach Ring, ~×8.0 at 45% on Refined Breach Ring).',
  },
  'omen-of-sinistral-coronation': {
    en: 'Omen of Sinistral Coronation',
    ru: 'Предзнаменование левой коронации',
    descRu: 'Следующая Сфера царей (Regal) гарантированно добавит ПРЕФИКС.',
    descEn: 'Next Regal Orb is guaranteed to add a PREFIX.',
  },
  'omen-of-dextral-coronation': {
    en: 'Omen of Dextral Coronation',
    ru: 'Предзнаменование правой коронации',
    descRu: 'Следующая Сфера царей (Regal) гарантированно добавит СУФФИКС.',
    descEn: 'Next Regal Orb is guaranteed to add a SUFFIX.',
  },
  'omen-of-sinistral-necromancy': {
    en: 'Omen of Sinistral Necromancy',
    ru: 'Предзнаменование левой некромантии',
    descRu: 'Следующая Кость Бездны гарантированно создаст осквернённый ПРЕФИКС.',
    descEn: 'Next Abyssal Bone is guaranteed to desecrate a PREFIX.',
  },
  'omen-of-dextral-necromancy': {
    en: 'Omen of Dextral Necromancy',
    ru: 'Предзнаменование правой некромантии',
    descRu: 'Следующая Кость Бездны гарантированно создаст осквернённый СУФФИКС.',
    descEn: 'Next Abyssal Bone is guaranteed to desecrate a SUFFIX.',
  },
  'omen-of-abyssal-echoes': {
    en: 'Omen of Abyssal Echoes',
    ru: 'Предзнаменование эха Бездны',
    descRu: 'Позволяет один раз перебросить все 3 варианта выбора при раскрытии осквернённого мода в Колодце душ.',
    descEn: 'Allows rerolling all 3 offered choices once when revealing a Desecrated modifier at the Well of Souls.',
  },
  'omen-of-the-sovereign': {
    en: 'Omen of the Sovereign',
    ru: 'Предзнаменование владыки (Уламан)',
    descRu: 'Гарантирует минимум 1 мод из пула Лича Уламана среди 3 вариантов в Колодце душ.',
    descEn: 'Guarantees at least 1 Ulaman Lich-pool modifier among the 3 Well of Souls choices.',
  },
  'omen-of-the-liege': {
    en: 'Omen of the Liege',
    ru: 'Предзнаменование сюзерена (Аманаму)',
    descRu: 'Гарантирует минимум 1 мод из пула Лича Аманаму среди 3 вариантов в Колодце душ.',
    descEn: 'Guarantees at least 1 Amanamu Lich-pool modifier among the 3 Well of Souls choices.',
  },
  'omen-of-the-blackblooded': {
    en: 'Omen of the Blackblooded',
    ru: 'Предзнаменование чернокровного (Кургал)',
    descRu: 'Гарантирует минимум 1 мод из пула Лича Кургала среди 3 вариантов в Колодце душ.',
    descEn: 'Guarantees at least 1 Kurgal Lich-pool modifier among the 3 Well of Souls choices.',
  },
  'omen-of-light': {
    en: 'Omen of Light',
    ru: 'Предзнаменование света',
    descRu: 'Следующая Сфера отмены гарантированно удалит ТОЛЬКО осквернённый (Desecrated) мод.',
    descEn: 'Next Orb of Annulment is guaranteed to remove ONLY a Desecrated modifier.',
  },
  'omen-of-sinistral-crystallisation': {
    en: 'Omen of Sinistral Crystallisation',
    ru: 'Предзнаменование левой кристаллизации',
    descRu: 'Следующая Совершенная/Осквернённая Сущность или Сплав удалит ТОЛЬКО ПРЕФИКС (на редком предмете).',
    descEn: 'Next Perfect/Corrupted Essence or Alloy removes ONLY a PREFIX on a Rare item.',
  },
  'omen-of-dextral-crystallisation': {
    en: 'Omen of Dextral Crystallisation',
    ru: 'Предзнаменование правой кристаллизации',
    descRu: 'Следующая Совершенная/Осквернённая Сущность или Сплав удалит ТОЛЬКО СУФФИКС (на редком предмете).',
    descEn: 'Next Perfect/Corrupted Essence or Alloy removes ONLY a SUFFIX on a Rare item.',
  },
  'omen-of-sinistral-annulment': {
    en: 'Omen of Sinistral Annulment',
    ru: 'Предзнаменование левой отмены',
    descRu: 'Следующая Сфера отмены гарантированно удалит только ПРЕФИКС.',
    descEn: 'Next Orb of Annulment is guaranteed to remove only a PREFIX.',
  },
  'omen-of-dextral-annulment': {
    en: 'Omen of Dextral Annulment',
    ru: 'Предзнаменование правой отмены',
    descRu: 'Следующая Сфера отмены гарантированно удалит только СУФФИКС.',
    descEn: 'Next Orb of Annulment is guaranteed to remove only a SUFFIX.',
  },
  'omen-of-greater-annulment': {
    en: 'Omen of Greater Annulment',
    ru: 'Предзнаменование великой отмены',
    descRu: 'Следующая Сфера отмены удалит 2 мода вместо 1.',
    descEn: 'Next Orb of Annulment removes 2 modifiers instead of 1.',
  },
  'omen-of-sinistral-alchemy': {
    en: 'Omen of Sinistral Alchemy',
    ru: 'Предзнаменование левой алхимии',
    descRu: 'Следующая Сфера алхимии заполнит максимум ПРЕФИКСОВ (3 префикса + 1 суффикс).',
    descEn: 'Next Orb of Alchemy rolls maximum PREFIXES (3 prefixes + 1 suffix).',
  },
  'omen-of-dextral-alchemy': {
    en: 'Omen of Dextral Alchemy',
    ru: 'Предзнаменование правой алхимии',
    descRu: 'Следующая Сфера алхимии заполнит максимум СУФФИКСОВ (1 префикс + 3 суффикса).',
    descEn: 'Next Orb of Alchemy rolls maximum SUFFIXES (1 prefix + 3 suffixes).',
  },
  'omen-of-sinistral-erasure': {
    en: 'Omen of Sinistral Erasure',
    ru: 'Предзнаменование левого стирания',
    descRu: 'Следующая Сфера хаоса удалит ТОЛЬКО ПРЕФИКС перед добавлением нового мода.',
    descEn: 'Next Chaos Orb removes ONLY a PREFIX before adding a new modifier.',
  },
  'omen-of-dextral-erasure': {
    en: 'Omen of Dextral Erasure',
    ru: 'Предзнаменование правого стирания',
    descRu: 'Следующая Сфера хаоса удалит ТОЛЬКО СУФФИКС перед добавлением нового мода.',
    descEn: 'Next Chaos Orb removes ONLY a SUFFIX before adding a new modifier.',
  },
  'omen-of-whittling': {
    en: 'Omen of Whittling',
    ru: 'Предзнаменование обтачивания',
    descRu: 'Следующая Сфера хаоса удалит мод с САМЫМ НИЗКИМ требуемым ilvl на предмете.',
    descEn: 'Next Chaos Orb removes the modifier with the LOWEST required item level.',
  },
  'omen-of-homogenising-exaltation': {
    en: 'Omen of Homogenising Exaltation',
    ru: 'Предзнаменование однородного возвышения',
    descRu: 'Следующая Сфера возвышения добавит мод, разделяющий тег с уже имеющимися модами на предмете (legacy).',
    descEn: 'Next Exalted Orb adds a modifier sharing a tag with existing modifiers on the item (legacy).',
  },
  'omen-of-homogenising-coronation': {
    en: 'Omen of Homogenising Coronation',
    ru: 'Предзнаменование однородной коронации',
    descRu: 'Следующая Сфера царей добавит мод, разделяющий тег с уже имеющимися модами на предмете (legacy).',
    descEn: 'Next Regal Orb adds a modifier sharing a tag with existing modifiers on the item (legacy).',
  },
  'omen-of-putrefaction': {
    en: 'Omen of Putrefaction',
    ru: 'Предзнаменование разложения',
    descRu: 'При следующей Кости Бездны заменяет все нерасколотые моды на нераскрытые (до 6) и оскверняет предмет.',
    descEn: 'Next Abyssal Bone replaces all non-fractured modifiers with up to 6 unrevealed modifiers and corrupts the item.',
  },
  'omen-of-sanctification': {
    en: 'Omen of Sanctification',
    ru: 'Предзнаменование освящения',
    descRu: 'Следующая Божественная сфера освящает предмет: перебрасывает и усиливает значения модов, блокируя дальнейший крафт.',
    descEn: 'Next Divine Orb sanctifies the item: rerolls and amplifies modifier values while locking further crafting.',
  },
  'omen-of-corruption': {
    en: 'Omen of Corruption',
    ru: 'Предзнаменование осквернения',
    descRu: 'Следующая Сфера ваал гарантированно изменит предмет (убирает исход «без изменений»).',
    descEn: 'Next Vaal Orb guarantees a corruption outcome (removes the no-change result).',
  },
  // Abyssal Bones
  'gnawed-jawbone': {
    en: 'Gnawed Jawbone',
    ru: 'Обглоданная челюсть',
    descRu: 'Кость Бездны для оружия/колчанов (ilvl ≤ 64): добавляет нераскрытый осквернённый мод (выбор 1 из 3 в Колодце душ).',
    descEn: 'Abyssal Bone for Weapons/Quivers (ilvl ≤ 64): adds an unrevealed Desecrated modifier (pick 1 of 3 at Well of Souls).',
  },
  'preserved-jawbone': {
    en: 'Preserved Jawbone',
    ru: 'Сохранившаяся челюсть',
    descRu: 'Кость Бездны для оружия/колчанов (любой ilvl): добавляет нераскрытый осквернённый мод (выбор 1 из 3 в Колодце душ).',
    descEn: 'Abyssal Bone for Weapons/Quivers (any ilvl): adds an unrevealed Desecrated modifier (pick 1 of 3 at Well of Souls).',
  },
  'ancient-jawbone': {
    en: 'Ancient Jawbone',
    ru: 'Древняя челюсть',
    descRu: 'Кость Бездны для оружия/колчанов (мин. тир ≥ ilvl 40): добавляет высокоуровневый нераскрытый осквернённый мод.',
    descEn: 'Abyssal Bone for Weapons/Quivers (min mod level 40): adds a high-tier unrevealed Desecrated modifier.',
  },
  'gnawed-rib': {
    en: 'Gnawed Rib',
    ru: 'Обглоданное ребро',
    descRu: 'Кость Бездны для брони/фокусов/щитов (ilvl ≤ 64): добавляет нераскрытый осквернённый мод (выбор 1 из 3 в Колодце душ).',
    descEn: 'Abyssal Bone for Armour/Foci/Shields (ilvl ≤ 64): adds an unrevealed Desecrated modifier (pick 1 of 3 at Well of Souls).',
  },
  'preserved-rib': {
    en: 'Preserved Rib',
    ru: 'Сохранившееся ребро',
    descRu: 'Кость Бездны для брони/фокусов/щитов (любой ilvl): добавляет нераскрытый осквернённый мод (выбор 1 из 3 в Колодце душ).',
    descEn: 'Abyssal Bone for Armour/Foci/Shields (any ilvl): adds an unrevealed Desecrated modifier (pick 1 of 3 at Well of Souls).',
  },
  'ancient-rib': {
    en: 'Ancient Rib',
    ru: 'Древнее ребро',
    descRu: 'Кость Бездны для брони/фокусов/щитов (мин. тир ≥ ilvl 40): добавляет высокоуровневый нераскрытый осквернённый мод.',
    descEn: 'Abyssal Bone for Armour/Foci/Shields (min mod level 40): adds a high-tier unrevealed Desecrated modifier.',
  },
  'gnawed-collarbone': {
    en: 'Gnawed Collarbone',
    ru: 'Обглоданная ключица',
    descRu: 'Кость Бездны для колец/амулетов/поясов (ilvl ≤ 64): добавляет нераскрытый осквернённый мод (выбор 1 из 3 в Колодце душ).',
    descEn: 'Abyssal Bone for Jewellery/Belts (ilvl ≤ 64): adds an unrevealed Desecrated modifier (pick 1 of 3 at Well of Souls).',
  },
  'preserved-collarbone': {
    en: 'Preserved Collarbone',
    ru: 'Сохранившаяся ключица',
    descRu: 'Кость Бездны для колец/амулетов/поясов (любой ilvl): добавляет нераскрытый осквернённый мод (выбор 1 из 3 в Колодце душ).',
    descEn: 'Abyssal Bone for Jewellery/Belts (any ilvl): adds an unrevealed Desecrated modifier (pick 1 of 3 at Well of Souls).',
  },
  'ancient-collarbone': {
    en: 'Ancient Collarbone',
    ru: 'Древняя ключица',
    descRu: 'Кость Бездны для колец/амулетов/поясов (мин. тир ≥ ilvl 40): добавляет высокоуровневый нераскрытый осквернённый мод.',
    descEn: 'Abyssal Bone for Jewellery/Belts (min mod level 40): adds a high-tier unrevealed Desecrated modifier.',
  },
  // Forgemarks 1.0 (Weapons / Armour / Jewellery)
  'crimson-iron': {
    en: 'Crimson Iron',
    ru: 'Багровое железо',
    descRu: 'Клеймо кузни 1.0 (оружие/колчаны): помечает выбранный обычный мод для перековки нового тира того же мода.',
    descEn: 'PoE 2 1.0 Forgemark (Weapons/Quivers): marks a chosen explicit modifier to reforge its tier.',
  },
  'sanguine-iron': {
    en: 'Sanguine Iron',
    ru: 'Кровавое железо',
    descRu: 'Великое клеймо кузни 1.0 (оружие/колчаны, мин. тир ≥ ilvl 35): перековывает выбранный мод в более высокий пул тиров.',
    descEn: 'Greater Forgemark 1.0 (Weapons/Quivers, min mod level 35): reforges a chosen modifier with tier floor 35.',
  },
  'sovereign-iron': {
    en: 'Sovereign Iron',
    ru: 'Владычное железо',
    descRu: 'Совершенное клеймо кузни 1.0 (оружие/колчаны, мин. тир ≥ ilvl 50): перековывает выбранный мод с порогом ilvl 50.',
    descEn: 'Perfect Forgemark 1.0 (Weapons/Quivers, min mod level 50): reforges a chosen modifier with tier floor 50.',
  },
  'sanguar-resin': {
    en: 'Sanguar Resin',
    ru: 'Смола сангвара',
    descRu: 'Улучшающее клеймо кузни 1.0 (оружие/колчаны, ilvl ≤ 35): повышает выбранный мод ровно на +1 тир.',
    descEn: 'Upgrading Forgemark 1.0 (Weapons/Quivers, ilvl ≤ 35): upgrades a chosen modifier by +1 tier.',
  },
  'scarlet-hide': {
    en: 'Scarlet Hide',
    ru: 'Алая шкура',
    descRu: 'Клеймо кузни 1.0 (броня/фокусы/пояса/щиты): помечает выбранный обычный мод для перековки нового тира.',
    descEn: 'PoE 2 1.0 Forgemark (Armour/Foci/Belts/Shields): marks a chosen explicit modifier to reforge its tier.',
  },
  'incurable-hide': {
    en: 'Incurable Hide',
    ru: 'Неизлечимая шкура',
    descRu: 'Великое клеймо кузни 1.0 (броня/фокусы/пояса/щиты, мин. тир ≥ ilvl 35): перековывает выбранный мод с порогом ilvl 35.',
    descEn: 'Greater Forgemark 1.0 (Armour/Foci/Belts/Shields, min mod level 35): reforges a chosen modifier with tier floor 35.',
  },
  'undying-hide': {
    en: 'Undying Hide',
    ru: 'Бессмертная шкура',
    descRu: 'Совершенное клеймо кузни 1.0 (броня/фокусы/пояса/щиты, мин. тир ≥ ilvl 50): перековывает выбранный мод с порогом ilvl 50.',
    descEn: 'Perfect Forgemark 1.0 (Armour/Foci/Belts/Shields, min mod level 50): reforges a chosen modifier with tier floor 50.',
  },
  'sanguar-thread': {
    en: 'Sanguar Thread',
    ru: 'Нить сангвара',
    descRu: 'Улучшающее клеймо кузни 1.0 (броня/фокусы/пояса/щиты, ilvl ≤ 35): повышает выбранный мод ровно на +1 тир.',
    descEn: 'Upgrading Forgemark 1.0 (Armour/Foci/Belts/Shields, ilvl ≤ 35): upgrades a chosen modifier by +1 tier.',
  },
  'vermilion-gold': {
    en: 'Vermilion Gold',
    ru: 'Киноварное золото',
    descRu: 'Клеймо кузни 1.0 (кольца/амулеты): помечает выбранный обычный мод для перековки нового тира.',
    descEn: 'PoE 2 1.0 Forgemark (Rings/Amulets): marks a chosen explicit modifier to reforge its tier.',
  },
  'auric-gold': {
    en: 'Auric Gold',
    ru: 'Златое золото',
    descRu: 'Великое клеймо кузни 1.0 (кольца/амулеты, мин. тир ≥ ilvl 35): перековывает выбранный мод с порогом ilvl 35.',
    descEn: 'Greater Forgemark 1.0 (Rings/Amulets, min mod level 35): reforges a chosen modifier with tier floor 35.',
  },
  'eternal-gold': {
    en: 'Eternal Gold',
    ru: 'Вечное золото',
    descRu: 'Совершенное клеймо кузни 1.0 (кольца/амулеты, мин. тир ≥ ilvl 50): перековывает выбранный мод с порогом ilvl 50.',
    descEn: 'Perfect Forgemark 1.0 (Rings/Amulets, min mod level 50): reforges a chosen modifier with tier floor 50.',
  },
  'sanguar-oil': {
    en: 'Sanguar Oil',
    ru: 'Масло сангвара',
    descRu: 'Улучшающее клеймо кузни 1.0 (кольца/амулеты, ilvl ≤ 35): повышает выбранный мод ровно на +1 тир.',
    descEn: 'Upgrading Forgemark 1.0 (Rings/Amulets, ilvl ≤ 35): upgrades a chosen modifier by +1 tier.',
  },
  // Breach Catalysts
  'reaver-catalyst': {
    en: 'Reaver Catalyst',
    ru: 'Разбойничий катализатор',
    descRu: 'Качество (Атака) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С Предзнаменованием катализованного возвышения усиливает вес тега Attack (~×5 / ~×7.4 / ~×8.0).',
    descEn: 'Attack quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Omen of Catalysing Exaltation, boosts Attack-tag roll weight.',
  },
  'adaptive-catalyst': {
    en: 'Adaptive Catalyst',
    ru: 'Адаптивный катализатор',
    descRu: 'Качество (Атрибуты) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Attribute.',
    descEn: 'Attribute quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Attribute-tag roll weight.',
  },
  'sibilant-catalyst': {
    en: 'Sibilant Catalyst',
    ru: 'Свистящий катализатор',
    descRu: 'Качество (Чары) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Caster.',
    descEn: 'Caster quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Caster-tag roll weight.',
  },
  'chayulas-catalyst': {
    en: "Chayula's Catalyst",
    ru: 'Катализатор Чаюлы',
    descRu: 'Качество (Хаос) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Chaos.',
    descEn: 'Chaos quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Chaos-tag roll weight.',
  },
  'tuls-catalyst': {
    en: "Tul's Catalyst",
    ru: 'Катализатор Тул',
    descRu: 'Качество (Холод) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Cold.',
    descEn: 'Cold quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Cold-tag roll weight.',
  },
  'carapace-catalyst': {
    en: 'Carapace Catalyst',
    ru: 'Панцирный катализатор',
    descRu: 'Качество (Защита) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Defences.',
    descEn: 'Defences quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Defences-tag roll weight.',
  },
  'xophs-catalyst': {
    en: "Xoph's Catalyst",
    ru: 'Катализатор Ксофа',
    descRu: 'Качество (Огонь) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Fire.',
    descEn: 'Fire quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Fire-tag roll weight.',
  },
  'flesh-catalyst': {
    en: 'Flesh Catalyst',
    ru: 'Плотский катализатор',
    descRu: 'Качество (Здоровье) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Life.',
    descEn: 'Life quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Life-tag roll weight.',
  },
  'eshs-catalyst': {
    en: "Esh's Catalyst",
    ru: 'Катализатор Иш',
    descRu: 'Качество (Молния) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Lightning.',
    descEn: 'Lightning quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Lightning-tag roll weight.',
  },
  'neural-catalyst': {
    en: 'Neural Catalyst',
    ru: 'Невральный катализатор',
    descRu: 'Качество (Мана) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Mana.',
    descEn: 'Mana quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Mana-tag roll weight.',
  },
  'necrotic-catalyst': {
    en: 'Necrotic Catalyst',
    ru: 'Некротический катализатор',
    descRu: 'Качество (Приспешники) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Minion.',
    descEn: 'Minion quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Minion-tag roll weight.',
  },
  'uul-netols-catalyst': {
    en: "Uul-Netol's Catalyst",
    ru: 'Катализатор Уул-Нетол',
    descRu: 'Качество (Физ.) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Physical.',
    descEn: 'Physical quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Physical-tag roll weight.',
  },
  'skittering-catalyst': {
    en: 'Skittering Catalyst',
    ru: 'Шуршащий катализатор',
    descRu: 'Качество (Скорость) на кольце/амулете (+до 20%, до 40%/45% на Кольцах Разлома). С катализованным возвышением усиливает вес тега Speed.',
    descEn: 'Speed quality on Rings/Amulets (up to +20%, +40%/45% on Breach Rings). With Catalysing Exaltation, boosts Speed-tag roll weight.',
  },
};

const RIB_CLASSES = new Set([
  'Focus',
  'Helmet',
  'Body Armour',
  'Gloves',
  'Boots',
  'TowerShield',
  'CrestShield',
  'Targe',
  'Buckler',
]);
const COLLARBONE_CLASSES = new Set(['Ring', 'Amulet', 'Belt']);
const WEAPON_FORGEMARK_CLASSES = new Set([
  'Wand',
  'Staff',
  'Sceptre',
  'Bow',
  'Crossbow',
  'Warstaff',
  'Quiver',
]);

/** Mirrors Rust `normalize_currency_key` (`catalog_bridge.rs`). */
export function normalizeCurrencySlug(raw: string): string {
  let out = '';
  let lastDash = true;
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (ch === "'" || ch === '\u2019') continue;
    const code = raw.charCodeAt(i);
    const isAlnum =
      (code >= 48 && code <= 57) ||
      (code >= 65 && code <= 90) ||
      (code >= 97 && code <= 122);
    if (isAlnum) {
      out += ch.toLowerCase();
      lastDash = false;
    } else if (!lastDash) {
      out += '-';
      lastDash = true;
    }
  }
  return out.endsWith('-') ? out.slice(0, -1) : out;
}

function boneSlugsForClass(itemClassId?: string): [string, string, string] {
  if (itemClassId && RIB_CLASSES.has(itemClassId)) {
    return ['preserved-rib', 'gnawed-rib', 'ancient-rib'];
  }
  if (itemClassId && COLLARBONE_CLASSES.has(itemClassId)) {
    return ['preserved-collarbone', 'gnawed-collarbone', 'ancient-collarbone'];
  }
  return ['preserved-jawbone', 'gnawed-jawbone', 'ancient-jawbone'];
}

function forgemarkSlugForClass(tierIdx: number, itemClassId?: string): string {
  if (itemClassId === 'Ring' || itemClassId === 'Amulet') {
    return ['vermilion-gold', 'auric-gold', 'eternal-gold', 'sanguar-oil'][tierIdx] ?? 'vermilion-gold';
  }
  if (!itemClassId || WEAPON_FORGEMARK_CLASSES.has(itemClassId)) {
    return ['crimson-iron', 'sanguine-iron', 'sovereign-iron', 'sanguar-resin'][tierIdx] ?? 'crimson-iron';
  }
  return ['scarlet-hide', 'incurable-hide', 'undying-hide', 'sanguar-thread'][tierIdx] ?? 'scarlet-hide';
}

function regalOrbSlug(suffix: string): string {
  if (suffix.endsWith('perfect_regal') || suffix.endsWith('regal_perfect')) return 'perfect-regal-orb';
  if (suffix.endsWith('greater_regal') || suffix.endsWith('regal_greater')) return 'greater-regal-orb';
  return 'regal-orb';
}

function exaltOrbSlug(suffix: string): string {
  if (suffix.endsWith('perfect_exalt') || suffix.endsWith('exalt_perfect')) return 'perfect-exalted-orb';
  if (suffix.endsWith('greater_exalt') || suffix.endsWith('exalt_greater')) return 'greater-exalted-orb';
  return 'exalted-orb';
}

function chaosOrbSlug(suffix: string): string {
  if (suffix.endsWith('perfect_chaos') || suffix.endsWith('chaos_perfect')) return 'perfect-chaos-orb';
  if (suffix.endsWith('greater_chaos') || suffix.endsWith('chaos_greater')) return 'greater-chaos-orb';
  return 'chaos-orb';
}

function pushUnique(out: string[], slug: string): void {
  if (slug && !out.includes(slug)) out.push(slug);
}

/**
 * Mirrors `resolve_action_icons_for_class` (`catalog_bridge.rs`) to return exact ordered
 * currency slugs for a solver `action_id` so shared Omen PNG icons stay 100% disambiguated.
 */
export function resolveActionSlugs(actionId: string, itemClassId?: string): string[] {
  const out: string[] = [];
  let id = actionId.trim();
  if (!id) return out;

  for (;;) {
    if (id.startsWith('hinekora_lock_')) {
      pushUnique(out, 'hinekoras-lock');
      id = id.slice('hinekora_lock_'.length);
    } else if (id.startsWith('lock_preview_')) {
      pushUnique(out, 'hinekoras-lock');
      id = id.slice('lock_preview_'.length);
    } else if (id.startsWith('lock_joint_')) {
      pushUnique(out, 'hinekoras-lock');
      const rest = id.slice('lock_joint_'.length);
      id = rest.split('__or__')[0] ?? rest;
    } else if (id.startsWith('lock_accept_')) {
      id = id.slice('lock_accept_'.length);
    } else {
      break;
    }
  }

  const fmMatch = /^(|greater_|perfect_|upgrading_)forgemark_\d+$/.exec(id);
  if (fmMatch) {
    const idx =
      fmMatch[1] === 'greater_' ? 1 : fmMatch[1] === 'perfect_' ? 2 : fmMatch[1] === 'upgrading_' ? 3 : 0;
    pushUnique(out, forgemarkSlugForClass(idx, itemClassId));
    return out;
  }

  if (
    id.startsWith('buy_') ||
    id === 'enter_market' ||
    id === 'continue_current' ||
    id === 'restart' ||
    id === 'sell_and_restart' ||
    id === 'new_white_base' ||
    id === 'scour'
  ) {
    return out;
  }

  if (id === 'lock_reject_reset') {
    pushUnique(out, 'blessed-orb');
    return out;
  }
  if (id === 'lock_reject_divine') {
    pushUnique(out, 'divine-orb');
    return out;
  }
  if (id === 'lock_reject_light_annul') {
    pushUnique(out, 'omen-of-light');
    pushUnique(out, 'orb-of-annulment');
    return out;
  }
  if (id.startsWith('lock_') || id.startsWith('hinekora_lock')) {
    pushUnique(out, 'hinekoras-lock');
    return out;
  }
  if (id.startsWith('essence_')) {
    pushUnique(out, normalizeCurrencySlug(id.slice('essence_'.length)));
    return out;
  }
  if (id.startsWith('sinistral_crystallisation_')) {
    pushUnique(out, 'omen-of-sinistral-crystallisation');
    const rest = id.slice('sinistral_crystallisation_'.length);
    pushUnique(out, normalizeCurrencySlug(rest.startsWith('essence_') ? rest.slice('essence_'.length) : rest));
    return out;
  }
  if (id.startsWith('dextral_crystallisation_')) {
    pushUnique(out, 'omen-of-dextral-crystallisation');
    const rest = id.slice('dextral_crystallisation_'.length);
    pushUnique(out, normalizeCurrencySlug(rest.startsWith('essence_') ? rest.slice('essence_'.length) : rest));
    return out;
  }

  const [preservedBone, gnawedBone, ancientBone] = boneSlugsForClass(itemClassId);

  switch (id) {
    case 'transmute':
      pushUnique(out, 'orb-of-transmutation');
      return out;
    case 'greater_transmute':
      pushUnique(out, 'greater-orb-of-transmutation');
      return out;
    case 'perfect_transmute':
      pushUnique(out, 'perfect-orb-of-transmutation');
      return out;
    case 'augment':
      pushUnique(out, 'orb-of-augmentation');
      return out;
    case 'greater_augment':
      pushUnique(out, 'greater-orb-of-augmentation');
      return out;
    case 'perfect_augment':
      pushUnique(out, 'perfect-orb-of-augmentation');
      return out;
    case 'regal':
      pushUnique(out, 'regal-orb');
      return out;
    case 'greater_regal':
      pushUnique(out, 'greater-regal-orb');
      return out;
    case 'perfect_regal':
      pushUnique(out, 'perfect-regal-orb');
      return out;
    case 'alchemy':
    case 'alchemy_magic':
      pushUnique(out, 'orb-of-alchemy');
      return out;
    case 'sinistral_alchemy':
    case 'sinistral_alchemy_magic':
      pushUnique(out, 'omen-of-sinistral-alchemy');
      pushUnique(out, 'orb-of-alchemy');
      return out;
    case 'dextral_alchemy':
    case 'dextral_alchemy_magic':
      pushUnique(out, 'omen-of-dextral-alchemy');
      pushUnique(out, 'orb-of-alchemy');
      return out;
    case 'exalt':
      pushUnique(out, 'exalted-orb');
      return out;
    case 'greater_exalt':
      pushUnique(out, 'greater-exalted-orb');
      return out;
    case 'perfect_exalt':
      pushUnique(out, 'perfect-exalted-orb');
      return out;
    case 'chaos':
      pushUnique(out, 'chaos-orb');
      return out;
    case 'greater_chaos':
      pushUnique(out, 'greater-chaos-orb');
      return out;
    case 'perfect_chaos':
      pushUnique(out, 'perfect-chaos-orb');
      return out;
    case 'annul':
      pushUnique(out, 'orb-of-annulment');
      return out;
    case 'light_annul':
    case 'omen_light_annul':
      pushUnique(out, 'omen-of-light');
      pushUnique(out, 'orb-of-annulment');
      return out;
    case 'sinistral_annul':
    case 'sinistral_annulment':
      pushUnique(out, 'omen-of-sinistral-annulment');
      pushUnique(out, 'orb-of-annulment');
      return out;
    case 'dextral_annul':
    case 'dextral_annulment':
      pushUnique(out, 'omen-of-dextral-annulment');
      pushUnique(out, 'orb-of-annulment');
      return out;
    case 'greater_annul':
    case 'greater_annulment':
      pushUnique(out, 'omen-of-greater-annulment');
      pushUnique(out, 'orb-of-annulment');
      return out;
    case 'greater_sinistral_annul':
    case 'greater_sinistral_annulment':
      pushUnique(out, 'omen-of-greater-annulment');
      pushUnique(out, 'omen-of-sinistral-annulment');
      pushUnique(out, 'orb-of-annulment');
      return out;
    case 'greater_dextral_annul':
    case 'greater_dextral_annulment':
      pushUnique(out, 'omen-of-greater-annulment');
      pushUnique(out, 'omen-of-dextral-annulment');
      pushUnique(out, 'orb-of-annulment');
      return out;
    case 'fracturing_orb':
      pushUnique(out, 'fracturing-orb');
      return out;
    case 'divine':
      pushUnique(out, 'divine-orb');
      return out;
    case 'sanctify_divine':
      pushUnique(out, 'omen-of-sanctification');
      pushUnique(out, 'divine-orb');
      return out;
    case 'vaal_orb':
      pushUnique(out, 'vaal-orb');
      return out;
    case 'corruption_vaal_orb':
      pushUnique(out, 'omen-of-corruption');
      pushUnique(out, 'vaal-orb');
      return out;
    case 'putrefaction_desecrate':
      pushUnique(out, 'omen-of-putrefaction');
      pushUnique(out, preservedBone);
      return out;
    case 'artificer_orb':
    case 'artificers-orb':
      pushUnique(out, 'artificers-orb');
      return out;
    case 'socket_astrids_creativity':
      pushUnique(out, 'astrids-creativity');
      return out;
    case 'socket_astrids_creativity_artificer':
      pushUnique(out, 'artificers-orb');
      pushUnique(out, 'astrids-creativity');
      return out;
    case 'abyssal_desecration':
    case 'resolve_desecration_roll':
      pushUnique(out, preservedBone);
      return out;
    case 'abyssal_echoes_desecration':
      pushUnique(out, 'omen-of-abyssal-echoes');
      pushUnique(out, preservedBone);
      return out;
    default:
      break;
  }

  if (id === 'abyssal_echoes_reveal' || id.startsWith('abyssal_echoes_reveal_')) {
    pushUnique(out, 'omen-of-abyssal-echoes');
    return out;
  }
  if (id === 'reveal_well' || id.startsWith('reveal_well_')) {
    return out;
  }
  if (
    id.startsWith('sinistral_necromancy_') ||
    id.startsWith('dextral_necromancy_') ||
    id.startsWith('sovereign_') ||
    id.startsWith('liege_') ||
    id.startsWith('blackblooded_') ||
    id.startsWith('gnawed_bone') ||
    id.startsWith('preserved_bone') ||
    id.startsWith('ancient_bone')
  ) {
    let rest = id;
    if (rest.startsWith('sinistral_necromancy_')) {
      pushUnique(out, 'omen-of-sinistral-necromancy');
      rest = rest.slice('sinistral_necromancy_'.length);
    } else if (rest.startsWith('dextral_necromancy_')) {
      pushUnique(out, 'omen-of-dextral-necromancy');
      rest = rest.slice('dextral_necromancy_'.length);
    }
    if (rest.startsWith('sovereign_')) {
      pushUnique(out, 'omen-of-the-sovereign');
      rest = rest.slice('sovereign_'.length);
    } else if (rest.startsWith('liege_')) {
      pushUnique(out, 'omen-of-the-liege');
      rest = rest.slice('liege_'.length);
    } else if (rest.startsWith('blackblooded_')) {
      pushUnique(out, 'omen-of-the-blackblooded');
      rest = rest.slice('blackblooded_'.length);
    }
    if (rest.startsWith('gnawed')) {
      pushUnique(out, gnawedBone);
    } else if (rest.startsWith('ancient')) {
      pushUnique(out, ancientBone);
    } else {
      pushUnique(out, preservedBone);
    }
    return out;
  }
  if (id.startsWith('whittling_')) {
    pushUnique(out, 'omen-of-whittling');
    const rest = id.slice('whittling_'.length);
    if (rest.startsWith('sinistral_')) {
      pushUnique(out, 'omen-of-sinistral-erasure');
      pushUnique(out, chaosOrbSlug(rest.slice('sinistral_'.length)));
    } else if (rest.startsWith('dextral_')) {
      pushUnique(out, 'omen-of-dextral-erasure');
      pushUnique(out, chaosOrbSlug(rest.slice('dextral_'.length)));
    } else {
      pushUnique(out, chaosOrbSlug(rest));
    }
    return out;
  }
  if (id.startsWith('sinistral_erasure_')) {
    pushUnique(out, 'omen-of-sinistral-erasure');
    pushUnique(out, chaosOrbSlug(id));
    return out;
  }
  if (id.startsWith('dextral_erasure_')) {
    pushUnique(out, 'omen-of-dextral-erasure');
    pushUnique(out, chaosOrbSlug(id));
    return out;
  }
  if (id.startsWith('sinistral_coronation_')) {
    pushUnique(out, 'omen-of-sinistral-coronation');
    pushUnique(out, regalOrbSlug(id));
    return out;
  }
  if (id.startsWith('dextral_coronation_')) {
    pushUnique(out, 'omen-of-dextral-coronation');
    pushUnique(out, regalOrbSlug(id));
    return out;
  }
  if (id.startsWith('homogenising_coronation_')) {
    pushUnique(out, 'omen-of-homogenising-coronation');
    pushUnique(out, regalOrbSlug(id));
    return out;
  }
  if (id.startsWith('catalysing_')) {
    pushUnique(out, 'omen-of-catalysing-exaltation');
    let rest = id.slice('catalysing_'.length).replace(/_q\d+$/, '');
    if (rest.startsWith('greater_exaltation_')) {
      pushUnique(out, 'omen-of-greater-exaltation');
      rest = rest.slice('greater_exaltation_'.length);
    } else if (rest.startsWith('greater_')) {
      pushUnique(out, 'omen-of-greater-exaltation');
      rest = rest.slice('greater_'.length);
    }
    if (rest.startsWith('sinistral_')) {
      pushUnique(out, 'omen-of-sinistral-exaltation');
      rest = rest.slice('sinistral_'.length);
    } else if (rest.startsWith('dextral_')) {
      pushUnique(out, 'omen-of-dextral-exaltation');
      rest = rest.slice('dextral_'.length);
    }
    const orb = exaltOrbSlug(rest);
    const catRaw = rest.replace(/_(perfect_exalt|greater_exalt|exalt)$/, '');
    if (catRaw && catRaw !== rest) {
      pushUnique(out, CATALYST_KIND_TO_SLUG.get(catRaw) ?? catRaw.replace(/_/g, '-'));
    }
    pushUnique(out, orb);
    return out;
  }
  if (
    id.startsWith('greater_omen_') ||
    id.startsWith('greater_exaltation_') ||
    id.startsWith('greater_sinistral_') ||
    id.startsWith('greater_dextral_')
  ) {
    pushUnique(out, 'omen-of-greater-exaltation');
    let rest = id;
    if (rest.startsWith('greater_omen_')) rest = rest.slice('greater_omen_'.length);
    else if (rest.startsWith('greater_exaltation_')) rest = rest.slice('greater_exaltation_'.length);
    else if (rest.startsWith('greater_')) rest = rest.slice('greater_'.length);
    if (rest.startsWith('sinistral_')) {
      pushUnique(out, 'omen-of-sinistral-exaltation');
      pushUnique(out, exaltOrbSlug(rest.slice('sinistral_'.length)));
    } else if (rest.startsWith('dextral_')) {
      pushUnique(out, 'omen-of-dextral-exaltation');
      pushUnique(out, exaltOrbSlug(rest.slice('dextral_'.length)));
    } else {
      pushUnique(out, exaltOrbSlug(rest));
    }
    return out;
  }
  if (id.startsWith('homogenising_')) {
    pushUnique(out, 'omen-of-homogenising-exaltation');
    let rest = id.slice('homogenising_'.length);
    if (rest.startsWith('greater_exaltation_')) {
      pushUnique(out, 'omen-of-greater-exaltation');
      rest = rest.slice('greater_exaltation_'.length);
    } else if (rest.startsWith('greater_omen_')) {
      pushUnique(out, 'omen-of-greater-exaltation');
      rest = rest.slice('greater_omen_'.length);
    } else if (rest.startsWith('greater_')) {
      const after = rest.slice('greater_'.length);
      if (
        after.startsWith('sinistral_') ||
        after.startsWith('dextral_') ||
        after === 'greater_exalt' ||
        after === 'perfect_exalt'
      ) {
        pushUnique(out, 'omen-of-greater-exaltation');
        rest = after;
      }
    }
    if (rest.startsWith('sinistral_')) {
      pushUnique(out, 'omen-of-sinistral-exaltation');
      pushUnique(out, exaltOrbSlug(rest.slice('sinistral_'.length)));
    } else if (rest.startsWith('dextral_')) {
      pushUnique(out, 'omen-of-dextral-exaltation');
      pushUnique(out, exaltOrbSlug(rest.slice('dextral_'.length)));
    } else {
      pushUnique(out, exaltOrbSlug(rest));
    }
    return out;
  }
  if (id.startsWith('sinistral_')) {
    pushUnique(out, 'omen-of-sinistral-exaltation');
    pushUnique(out, exaltOrbSlug(id));
    return out;
  }
  if (id.startsWith('dextral_')) {
    pushUnique(out, 'omen-of-dextral-exaltation');
    pushUnique(out, exaltOrbSlug(id));
    return out;
  }

  // Fallback for bare essence / alloy IDs (e.g. `greater_essence_of_sorcery`, `transcendent-alloy`).
  const norm = normalizeCurrencySlug(id);
  if (norm.includes('essence') || norm.includes('alloy') || norm in CURRENCY_META) {
    pushUnique(out, norm);
  }
  return out;
}

function formatPriceBadge(currency: CatalogCurrencyDto | undefined, divRate: number): string | undefined {
  if (!currency) return undefined;
  if (currency.price_status === 'unavailable') return undefined;
  if (!Number.isFinite(currency.price_ex) || currency.price_ex <= 0) return undefined;
  const formatted = formatCost(currency.price_ex, divRate);
  return currency.price_status === 'estimated' ? `~${formatted}` : formatted;
}

function isAlloySlugOrName(slug: string, nameEn: string): boolean {
  const low = `${slug} ${nameEn}`.toLowerCase();
  return low.includes('alloy');
}

function isReplaceOnRareEssence(slug: string, nameEn: string): boolean {
  if (isAlloySlugOrName(slug, nameEn)) return true;
  if (slug.startsWith('perfect-essence-')) return true;
  return (
    slug === 'essence-of-delirium' ||
    slug === 'essence-of-horror' ||
    slug === 'essence-of-hysteria' ||
    slug === 'essence-of-insanity' ||
    slug === 'essence-of-the-abyss' ||
    slug === 'essence-of-the-breach'
  );
}

function formatMatchedEssenceTier(
  fam: WandModFamilyDto,
  tier: WandModTierDto,
  lang: ModLangMode,
): string {
  const isEn = lang === 'en';
  const slotTag = fam.slot === 'Prefix' ? (isEn ? '[P]' : '[П]') : isEn ? '[S]' : '[С]';
  const statText = formatTierStatText(tier, lang).trim();
  const famLabel = formatLabel(fam.label_en, fam.label_ru, lang);
  const roll = tier.roll_summary?.trim() ?? '';
  if (statText) {
    return `${slotTag} ${statText}`;
  }
  return roll ? `${slotTag} ${famLabel} (${roll})` : `${slotTag} ${famLabel}`;
}

function buildEssenceBody(
  slug: string,
  nameEn: string,
  families: WandModFamilyDto[] | null | undefined,
  lang: ModLangMode,
): string {
  const isEn = lang === 'en';
  const lines: string[] = [];

  if (slug === 'essence-of-the-abyss') {
    lines.push(
      isEn
        ? 'Replaces 1 random non-fractured modifier on a Rare item with Mark of the Abyssal Lord (consumed on Desecration to guarantee a Desecrated mod).'
        : 'Заменяет 1 случайный нерасколотый мод на редком предмете Меткой Повелителя Бездны (сгорает при осквернении и гарантирует осквернённый мод).',
    );
  } else if (slug === 'essence-of-the-breach') {
    lines.push(
      isEn
        ? 'Replaces 1 random non-fractured modifier on a Rare item with a Fractured + Crafted modifier.'
        : 'Заменяет 1 случайный нерасколотый мод на редком предмете на расколотый + крафтовый мод.',
    );
  } else if (isAlloySlugOrName(slug, nameEn)) {
    lines.push(
      isEn
        ? 'Verisium Alloy: replaces 1 random non-fractured modifier on a Rare item with the guaranteed mod below (uses crafted-mod slot; pairs with Crystallisation Omens).'
        : 'Сплав веризия: удаляет 1 случайный нерасколотый мод на редком предмете и добавляет гарантированный мод ниже (занимает крафт-слот; работает с Оменами кристаллизации).',
    );
  } else if (isReplaceOnRareEssence(slug, nameEn)) {
    lines.push(
      isEn
        ? 'Replaces 1 random non-fractured modifier on a Rare item with the guaranteed mod below (uses crafted-mod slot; pairs with Crystallisation Omens).'
        : 'Удаляет 1 случайный нерасколотый мод на редком предмете и добавляет гарантированный мод ниже (занимает крафт-слот; работает с Оменами кристаллизации).',
    );
  } else {
    lines.push(
      isEn
        ? 'Upgrades a Magic item to Rare with the guaranteed modifier below (uses crafted-mod slot).'
        : 'Улучшает волшебный предмет до редкого с гарантированным модом ниже (занимает крафт-слот).',
    );
  }

  if (families?.length && slug !== 'essence-of-the-abyss') {
    const matched: string[] = [];
    const seen = new Set<string>();
    const targetNameLow = nameEn.trim().toLowerCase();
    for (const fam of families) {
      for (const tier of fam.tiers) {
        if (!tier.essence_name_en) continue;
        const tNorm = normalizeCurrencySlug(tier.essence_name_en);
        if (tNorm !== slug && tier.essence_name_en.trim().toLowerCase() !== targetNameLow) {
          continue;
        }
        const dedupKey = `${fam.family_key}|${tier.mod_id}`;
        if (seen.has(dedupKey)) continue;
        seen.add(dedupKey);
        matched.push(formatMatchedEssenceTier(fam, tier, lang));
      }
    }
    if (matched.length > 0) {
      lines.push(...matched.slice(0, 4).map((m) => `• ${m}`));
      if (matched.length > 4) {
        lines.push(isEn ? `• +${matched.length - 4} more…` : `• и ещё ${matched.length - 4}…`);
      }
    }
  }

  return lines.join('\n');
}

function findCurrencyBySlug(
  slug: string,
  currencies: CatalogCurrencyDto[] | null | undefined,
): CatalogCurrencyDto | undefined {
  if (!currencies?.length) return undefined;
  return (
    currencies.find((c) => c.id === slug) ??
    currencies.find((c) => normalizeCurrencySlug(c.name_en) === slug)
  );
}

function findUniqueCurrencyByIcon(
  iconFile: string,
  currencies: CatalogCurrencyDto[] | null | undefined,
): CatalogCurrencyDto | undefined {
  if (!currencies?.length || !iconFile) return undefined;
  let found: CatalogCurrencyDto | undefined;
  for (const c of currencies) {
    if (c.icon_file === iconFile) {
      if (found) return undefined; // ambiguous shared icon (e.g. multiple Omens)
      found = c;
    }
  }
  return found;
}

function isBoneSlug(slug: string): boolean {
  return slug.endsWith('-jawbone') || slug.endsWith('-rib') || slug.endsWith('-collarbone');
}

function humanizeSlug(slug: string): string {
  return slug
    .split('-')
    .filter(Boolean)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(' ');
}

function buildTooltipForSlug(
  slug: string,
  opts: CurrencyTooltipOpts | undefined,
): CurrencyTooltipInfo | null {
  if (!slug || slug === 'entry-base' || slug === 'salvage-credit') return null;

  const lang: ModLangMode = opts?.lang ?? 'ru';
  const isEn = lang === 'en';
  const divRate = opts?.divRate ?? 120;
  const currency = findCurrencyBySlug(slug, opts?.currencies);
  const meta = CURRENCY_META[slug];

  const nameEn = currency?.name_en || meta?.en || humanizeSlug(slug);
  const nameRu = currency?.name_ru || meta?.ru || nameEn;
  const title = formatLabel(nameEn, nameRu, lang);
  const price = formatPriceBadge(currency, divRate);

  if (meta) {
    return {
      title,
      body: isEn ? meta.descEn : meta.descRu,
      price,
    };
  }

  const isEssenceOrAlloy =
    slug.includes('essence') ||
    slug.includes('alloy') ||
    currency?.category === 'Essences' ||
    (opts?.families?.some((f) =>
      f.tiers.some((t) => t.essence_name_en && normalizeCurrencySlug(t.essence_name_en) === slug),
    ) ??
      false);

  if (isEssenceOrAlloy) {
    return {
      title,
      body: buildEssenceBody(slug, nameEn, opts?.families, lang),
      price,
    };
  }

  if (currency) {
    const catBody = isEn
      ? `Crafting material (${currency.category}).`
      : `Крафтовая валюта (${currency.category}).`;
    return { title, body: catBody, price };
  }

  return null;
}

export function formatCurrencyTooltip(
  slugOrIconFile: string | null | undefined,
  opts?: CurrencyTooltipOpts,
): CurrencyTooltipInfo | null {
  const raw = slugOrIconFile?.trim();
  if (!raw) return null;

  // 1. Direct slug map (e.g. breakdown `row.name_en` -> `currency_slugs[name_en]`)
  const mappedSlug = opts?.currencySlugs?.[raw];
  if (mappedSlug) {
    return buildTooltipForSlug(mappedSlug, opts);
  }

  // 2. If it looks like an image filename, resolve uniquely via `currencies`
  if (/\.(png|webp|jpg|jpeg|svg)$/i.test(raw)) {
    const unique = findUniqueCurrencyByIcon(raw, opts?.currencies);
    return unique ? buildTooltipForSlug(unique.id, opts) : null;
  }

  // 3. Direct slug or display name normalized to slug
  const norm = normalizeCurrencySlug(raw);
  return buildTooltipForSlug(norm, opts);
}

export function resolveActionIconTooltips(
  actionId: string | null | undefined,
  iconFiles: readonly string[],
  opts?: CurrencyTooltipOpts,
): Array<CurrencyTooltipInfo | null> {
  if (!iconFiles.length) return [];

  const slugs = actionId ? resolveActionSlugs(actionId, opts?.itemClassId) : [];
  if (!slugs.length) {
    return iconFiles.map((ic) => formatCurrencyTooltip(ic, opts));
  }

  // Refine class-dependent bone/forgemark slug if `iconFile` uniquely identifies the exact currency
  const refineSlugForIcon = (slug: string, iconFile: string): string => {
    const unique = findUniqueCurrencyByIcon(iconFile, opts?.currencies);
    if (unique && isBoneSlug(slug) && isBoneSlug(unique.id)) {
      return unique.id;
    }
    return slug;
  };

  if (slugs.length === iconFiles.length) {
    return iconFiles.map((ic, i) => buildTooltipForSlug(refineSlugForIcon(slugs[i], ic), opts));
  }

  // When Rust deduped two slugs sharing the exact same icon_file, align by `icon_file` and merge
  return iconFiles.map((ic, i) => {
    const matchedSlugs = slugs.filter((s) => {
      const c = findCurrencyBySlug(s, opts?.currencies);
      return c?.icon_file === ic;
    });
    if (matchedSlugs.length === 1) {
      return buildTooltipForSlug(refineSlugForIcon(matchedSlugs[0], ic), opts);
    }
    if (matchedSlugs.length > 1) {
      const tips = matchedSlugs
        .map((s) => buildTooltipForSlug(s, opts))
        .filter((t): t is CurrencyTooltipInfo => t !== null);
      if (tips.length > 0) {
        return {
          title: tips.map((t) => t.title).join(' + '),
          body: tips.map((t) => `• ${t.title}: ${t.body}`).join('\n'),
          price: tips.map((t) => t.price).filter(Boolean).join(' + ') || undefined,
        };
      }
    }
    if (i < slugs.length) {
      return buildTooltipForSlug(refineSlugForIcon(slugs[i], ic), opts);
    }
    return formatCurrencyTooltip(ic, opts);
  });
}
