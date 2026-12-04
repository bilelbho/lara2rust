<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Model;

class Tag extends Model
{
    protected $guarded = [];

    public function accounts()
    {
        return $this->hasMany(Account::class);
    }

    public function budgets()
    {
        return $this->hasMany(Budget::class);
    }

    public function categories()
    {
        return $this->hasMany(Category::class);
    }

    public function currencies()
    {
        return $this->hasMany(Currency::class);
    }

    public function invoices()
    {
        return $this->hasMany(Invoice::class);
    }

    public function payees()
    {
        return $this->hasMany(Payee::class);
    }

    public function projects()
    {
        return $this->hasMany(Project::class);
    }
}
